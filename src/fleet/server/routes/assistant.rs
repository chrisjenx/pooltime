//! `/fleet/v1/assistant/*`: what views and the app read and do with the supervising assistant:
//! its items (needs you, to check, handled), the owner's answers, undo, "that was wrong" and
//! dismiss, per-project and per-session settings, the global pause, the activity feed and
//! sessions the owner drives; plus the report answer agents get. All `Role::View` but the rules
//! (`Role::Admin`), and all `404` while the assistant is off.
//!
//! Every profile is a tenant of its own: a compare runs only on the machine holding the session
//! (its agent routes it to the session's profile), never elsewhere, and text from a profile that
//! keeps none (`store_text` off) is never written to `fleet.db`: such items carry their in-memory
//! text when the server has it, or the question is fetched live and only returned. Logs carry
//! ids, kinds and outcomes, never session or owner text.

use std::collections::{BTreeMap, BTreeSet, HashMap, HashSet};
use std::path::PathBuf;
use std::sync::Arc;
use std::time::Instant;

use axum::extract::{Path, Query, State};
use axum::http::{HeaderMap, StatusCode};
use axum::routing::{get, post, put};
use axum::{Json, Router};
use bytes::Bytes;
use pooltime_plugin::{Peek, Question};
use serde::{Deserialize, Deserializer, Serialize};
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::{authorize, json_body, not_blank, ApiError, Shared};
use crate::config::{Care, Level, ProfilePolicy};
use crate::fleet::ask::{self, Askable, Refusal};
use crate::fleet::claude::actions::REPLY_QUEUED;
use crate::fleet::decision;
use crate::fleet::dialog::{self, DialogAnswer};
use crate::fleet::looks::Tracker;
use crate::fleet::proto::{
    Command, FleetSession, OptionMeans, PastedImage, ProjectSummary, ReportAnswer, SaidAt,
    SessionState, Snapshot, StallKind, ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, INTERRUPTED,
    NO_HOOK, STOPPED_FOR_MOVE,
};
use crate::fleet::server::assistant::budget::BudgetView;
use crate::fleet::server::assistant::dialogs;
use crate::fleet::server::assistant::levels::{self, Suggestion};
use crate::fleet::server::assistant::rules::{Change, Rule, Rules};
use crate::fleet::server::assistant::run::{
    self, asked_of, figures_since, looks_of, name_numbers, owner_typed_at, shown_question,
    JUDGE_SLACK,
};
use crate::fleet::server::assistant::stall;
use crate::fleet::server::assistant::store::{
    answer_key, ActivityEntry, AskState, AskedOf, AssistantStore, Figures, Habit, Item, ItemKind,
    Outcome, Proposal, Reopen, Resolution, Scope, Setting,
};
use crate::fleet::server::assistant::{repo_project, Assistant, Lookup, RepliedBefore};
use crate::fleet::server::auth::Role;
use crate::fleet::server::registry::EnqueueError;
use crate::fleet::server::CallError;
use crate::util::now_ms;

const DAY_MS: u64 = 24 * 3600 * 1000;
/// How long the owner's own reply waits on the peek that lets it be compared: past this the
/// reply goes out uncompared rather than late.
const OWNER_PEEK_WAIT: std::time::Duration = std::time::Duration::from_secs(3);
/// Activity entries listed when the view gives no `limit`, and the most it may ask for.
const ACTIVITY_DEFAULT: usize = 50;
const ACTIVITY_MAX: usize = 500;

pub(super) fn routes() -> Router<Shared> {
    Router::new()
        .route("/fleet/v1/assistant", get(overview))
        .route("/fleet/v1/assistant/items/{id}", get(item_get))
        .route(
            "/fleet/v1/assistant/items/{id}/answer",
            post(answer).layer(axum::extract::DefaultBodyLimit::max(super::PASTE_LIMIT)),
        )
        .route("/fleet/v1/assistant/items/{id}/ask", post(ask_session))
        .route("/fleet/v1/assistant/items/{id}/looked", post(looked))
        .route("/fleet/v1/assistant/items/{id}/undo", post(undo))
        .route("/fleet/v1/assistant/items/{id}/wrong", post(wrong))
        .route("/fleet/v1/assistant/items/{id}/confirm", post(confirm))
        .route("/fleet/v1/assistant/items/{id}/dismiss", post(dismiss))
        .route("/fleet/v1/assistant/items/{id}/restore", post(restore))
        .route("/fleet/v1/assistant/projects", get(projects))
        .route(
            "/fleet/v1/assistant/projects/suggestion/dismiss",
            post(dismiss_suggestion),
        )
        .route("/fleet/v1/assistant/settings", put(put_settings))
        .route("/fleet/v1/assistant/rules", get(rules_show))
        .route("/fleet/v1/assistant/rules/add", post(rules_add))
        .route("/fleet/v1/assistant/rules/remove", post(rules_remove))
        .route("/fleet/v1/assistant/rules/accept", post(rules_accept))
        .route("/fleet/v1/assistant/rules/decline", post(rules_decline))
        .route(
            "/fleet/v1/assistant/trackers",
            get(trackers_show).post(tracker_set),
        )
        .route("/fleet/v1/assistant/pause", post(pause))
        .route("/fleet/v1/assistant/activity", get(activity))
        .route(
            "/fleet/v1/assistant/sessions/{session_id}/driving",
            post(driving),
        )
}

/// The answer to `machine`'s report: the level and care of its own sessions, the pause, and
/// needs-you counts of the profiles it serves.
pub(super) async fn report_answer(
    state: &Shared,
    a: &Arc<Assistant>,
    machine: String,
) -> Result<ReportAnswer, ApiError> {
    let snap = state.snapshot();
    let a = a.clone();
    let summary = tokio::task::spawn_blocking(move || a.machine_summary(&machine, &snap))
        .await
        .map_err(|_| store_failed())?;
    Ok(ReportAnswer {
        assistant: Some(summary),
        ..ReportAnswer::default()
    })
}

// ---- shared helpers ----

/// The caller holds a view token and the assistant is on.
fn view(state: &Shared, headers: &HeaderMap) -> Result<Arc<Assistant>, ApiError> {
    authorize(state, headers, Role::View)?;
    state
        .assistant
        .clone()
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "the assistant is off"))
}

fn store_failed() -> ApiError {
    ApiError::new(
        StatusCode::INTERNAL_SERVER_ERROR,
        "the assistant's store failed",
    )
}

/// Run `f` on the store off the async threads.
async fn db<T: Send + 'static>(
    a: &Assistant,
    f: impl FnOnce(&AssistantStore) -> anyhow::Result<T> + Send + 'static,
) -> Result<T, ApiError> {
    let store = a.store().clone();
    match tokio::task::spawn_blocking(move || f(&store)).await {
        Ok(Ok(v)) => Ok(v),
        Ok(Err(e)) => {
            tracing::warn!(error = %e, "assistant route: store failed");
            Err(store_failed())
        }
        Err(_) => Err(store_failed()),
    }
}

fn item_id(raw: &str) -> Result<i64, ApiError> {
    raw.parse::<i64>()
        .ok()
        .filter(|id| *id > 0)
        .ok_or_else(|| ApiError::new(StatusCode::BAD_REQUEST, "the item id must be a number"))
}

/// The item as views get it: [`Assistant::with_text`], under its repo's project. One made before
/// sessions were filed by repo names its worktree or folder, and a level or care set from it
/// would land on a project no session uses, not on the repo's row. What its steps were read from is
/// for the next look alone.
fn shown(a: &Assistant, item: Item) -> Item {
    let mut item = a.with_text(item);
    item.project = repo_project(&item.project);
    if let Some(b) = &mut item.brief {
        b.todo_read = None;
    }
    item
}

async fn load(a: &Arc<Assistant>, id: i64) -> Result<Item, ApiError> {
    let item = db(a, move |st| st.item(id))
        .await?
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such item"))?;
    Ok(shown(a, item))
}

/// A `profile=` filter; blank means none.
fn filter_of(profile: Option<String>) -> Option<String> {
    profile.filter(|p| !p.trim().is_empty())
}

fn kept(filter: &Option<String>, profile: &str) -> bool {
    filter.as_deref().is_none_or(|f| f == profile)
}

/// The policy of `profile` when no session of it is at hand: pooled when a machine says so.
fn profile_policy(a: &Assistant, snap: &Snapshot, profile: &str) -> ProfilePolicy {
    let listed: Vec<bool> = snap
        .machines
        .iter()
        .flat_map(|m| &m.profiles)
        .filter(|p| p.id == profile)
        .map(|p| p.pooled)
        .collect();
    if listed.is_empty() && profile == "default" {
        // As `policy_for` treats a session of an agent that names no profile.
        return a.cfg().policy(None, false);
    }
    a.cfg().policy(Some(profile), listed.contains(&true))
}

/// The online machine holding `session_id` and the session's policy.
fn holder(
    state: &Shared,
    a: &Assistant,
    session_id: &str,
) -> Result<(String, ProfilePolicy, String), ApiError> {
    let snap = state.snapshot();
    let s = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == session_id)
        .ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, "no online machine has that session")
        })?;
    Ok((
        s.machine.clone(),
        a.policy_for(s, &snap),
        repo_project(&s.info.project),
    ))
}

/// The code of an answer that is with the session, which did not start.
const QUEUED: &str = "queued";

fn moved_on() -> ApiError {
    let said = "the session has moved on: send with \"force\": true to answer anyway";
    ApiError::new(StatusCode::CONFLICT, said).coded(Refusal::MovedOn.as_str())
}

/// Send the owner's `text` to the session, for the open `dialog` alone where that is known
/// ([`stall::expects`]). Errors are fixed text: the agent's own is not passed on.
async fn send_reply(
    state: &Shared,
    machine: &str,
    session_id: &str,
    (text, images): (String, Vec<PastedImage>),
    dialog: Option<String>,
) -> Result<(), ApiError> {
    let with_images = !images.is_empty();
    let command = Command::Reply {
        session_id: session_id.to_string(),
        text,
        images,
        dialog,
        send_id: None,
        tried_ms_ago: None,
    };
    match state
        .call(machine, command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => Ok(()),
        Ok(r) if run::moved_on(&r) => Err(moved_on()),
        Ok(r) if run::is_queued(&r) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            format!(
                "{REPLY_QUEUED} but the session did not restart; it is sent when the session \
                 next starts"
            ),
        )
        .coded(QUEUED)),
        Ok(r) if run::unsure(&r) => Err(ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the session did not confirm the reply: it may not have been delivered",
        )),
        Ok(_) => Err(ApiError::new(
            StatusCode::BAD_GATEWAY,
            "the session did not take the reply",
        )),
        Err(CallError::Timeout) => Err(ApiError::new(
            StatusCode::GATEWAY_TIMEOUT,
            "the machine did not answer: the reply may not have been delivered",
        )),
        Err(CallError::Enqueue(EnqueueError::Offline(_))) => Err(ApiError::new(
            StatusCode::CONFLICT,
            "the session's machine is offline",
        )),
        Err(CallError::Enqueue(EnqueueError::Unsupported(_))) => Err(ApiError::new(
            StatusCode::CONFLICT,
            if with_images {
                "the session's machine cannot take images: its pooltime is too old"
            } else {
                "the session's machine cannot take replies"
            },
        )),
    }
}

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

/// Make each of `names` the name that a question of the open dialog has there: an item says one
/// shorter, and without the home folder's name. One that fits several of the `questions` stays.
pub(super) fn own_names<'a>(
    (s, p): (&FleetSession, &Peek),
    stall: StallKind,
    questions: &[Question],
    names: impl IntoIterator<Item = &'a mut String>,
) {
    let said = asked_of(s, p, stall).map_or(Vec::new(), |a| a.dialog);
    for name in names {
        if questions.iter().any(|o| o.question == *name) {
            continue;
        }
        let mut at = (said.iter().zip(questions)).filter(|(i, _)| i.question == *name);
        if let (Some((_, own)), None) = (at.next(), at.next()) {
            name.clone_from(&own.question);
        }
    }
}

/// A reply for a dialog that is not open (any more). Nothing was sent.
pub(super) fn dialog_over() -> ApiError {
    let said = "the session has moved on: that question is not the one open there";
    ApiError::new(StatusCode::CONFLICT, said).coded(Refusal::MovedOn.as_str())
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

impl<'a> Its<'a> {
    fn only(dialog: &'a str) -> Its<'a> {
        Its {
            dialog,
            ..Its::default()
        }
    }

    /// For answers that another session passes on, which never go as a message.
    fn passed_on(dialog: &'a str) -> Its<'a> {
        Its {
            one_text: true,
            ..Its::only(dialog)
        }
    }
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
        Err(e) if e.code() == Some(Refusal::MovedOn.as_str()) => Err(dialog_over()),
        Err(e) if e.0 == StatusCode::BAD_REQUEST => Ok(false),
        given => given,
    }?;
    if !given {
        sayable(answers.0)?;
    }
    Ok(given)
}

const OFFLINE: &str = "the session's machine is offline";
const STOPPED: &str =
    "the session is stopped while it moves to another machine: see what it asks once it runs there";

/// Whether answers were refused before anyone looked for an earlier try of them.
pub(super) fn not_looked_for(e: &ApiError) -> bool {
    e.code() == Some(TRY_AGAIN) && [OFFLINE, STOPPED].contains(&e.message())
}

/// Whether the dialog that an answer was for is over: it had another one, or this one before.
pub(super) fn is_over(e: &ApiError) -> bool {
    e.code() == Some(Refusal::MovedOn.as_str()) || e.code() == Some(FIRST)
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
    if run::moved_on(&r) {
        return Err(moved_on());
    }
    Err(match r.error.as_deref().unwrap_or_default() {
        NO_HOOK => return Ok(false),
        STOPPED_FOR_MOVE => try_again(STOPPED),
        ANSWERED_FIRST => ApiError::new(
            StatusCode::CONFLICT,
            "that dialog was answered in the session first: your answer was not used",
        )
        .coded(FIRST),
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

/// An owner action that sends a reply for an item, held so a second one (another device) waits
/// its turn instead of sending twice.
struct Claim {
    a: Arc<Assistant>,
    id: i64,
}

impl Claim {
    fn take(a: &Arc<Assistant>, id: i64) -> Result<Claim, ApiError> {
        if a.claim(id) {
            Ok(Claim { a: a.clone(), id })
        } else {
            Err(ApiError::new(
                StatusCode::CONFLICT,
                "another action on that item is under way",
            ))
        }
    }
}

impl Drop for Claim {
    fn drop(&mut self) {
        self.a.release(self.id);
    }
}

/// An owner's activity entry about `item`.
fn owner_entry(item: &Item, kind: &str, text: String, at: u64) -> ActivityEntry {
    ActivityEntry {
        at,
        profile: item.profile.clone(),
        session_id: Some(item.session_id.clone()),
        project: Some(item.project.clone()),
        kind: kind.into(),
        text,
        item_id: Some(item.id),
        by_owner: true,
        text_stored: item.text_stored,
    }
}

/// Views refetch, and the loop looks again.
fn changed(state: &Shared, a: &Assistant) {
    a.bump();
    state.bump();
}

// ---- GET /fleet/v1/assistant ----

#[derive(Deserialize)]
struct OverviewQuery {
    since: Option<u64>,
    profile: Option<String>,
}

#[derive(Serialize)]
struct Overview {
    enabled: bool,
    paused: bool,
    needs_you: Vec<Listed>,
    to_check: Vec<Listed>,
    handled: Vec<Item>,
    /// Jobs of the owner's that they put off ([`Item::later`]): they wait on nobody.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    jobs: Vec<Item>,
    /// Items the owner answered in the session itself ([`Item::answered`]), since then too.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    answered: Vec<Item>,
    judging: Vec<String>,
    budgets: Vec<BudgetView>,
    rules_paths: BTreeMap<String, PathBuf>,
    /// Each online session's level now, its own setting and its profile's cap, so a view shows
    /// and steps the right one.
    #[serde(skip_serializing_if = "BTreeMap::is_empty")]
    sessions: BTreeMap<String, SessionLevels>,
}

/// An open item as the overview lists it: the item, and what the owner did with the last like
/// ones (absent when there were none, for a permission prompt and for an always-ask item).
#[derive(Serialize)]
struct Listed {
    #[serde(flatten)]
    item: Item,
    #[serde(skip_serializing_if = "Option::is_none")]
    habit: Option<Habit>,
    /// It waits to be read again: what it says is from before facts.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    reread: bool,
}

/// How far back a habit looks.
const HABIT_DAYS_MS: u64 = 60 * DAY_MS;

/// A session's level and care in effect, its own stored level (absent when it inherits) and the
/// cap of its profile.
#[derive(Serialize)]
struct SessionLevels {
    level: Level,
    #[serde(skip_serializing_if = "Option::is_none")]
    stored: Option<Level>,
    max_level: Level,
    care: crate::config::Care,
}

/// [`shown`], as a list has it: of what was asked only the short parts.
fn brief_shown(a: &Assistant, item: Item) -> Item {
    let mut item = shown(a, item);
    item.asked = item.asked.map(AskedOf::shortened);
    item
}

/// Open items split the way the loop counts them: one item per session needs the owner, its
/// newest that waits ([`Item::waits`]: held and would-hold items, and its open would-reply);
/// loose ends that ask nothing, guesses not yet kept and any older waiting item are to check.
/// Sent replies are listed under `handled` (since `since`, default the last day).
async fn overview(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<OverviewQuery>,
) -> Result<Json<Overview>, ApiError> {
    let a = view(&state, &headers)?;
    let filter = filter_of(q.profile);
    let since = q.since.unwrap_or_else(|| now_ms().saturating_sub(DAY_MS));
    let snap = state.snapshot();
    let habit_since = now_ms().saturating_sub(HABIT_DAYS_MS);
    let profiles = filter.clone();
    let (paused, open, [handled, jobs, answered], habits) = db(&a, move |st| {
        let open: Vec<Item> = st
            .open_items()?
            .into_iter()
            .filter(|i| kept(&profiles, &i.profile))
            .collect();
        // Once per kind of like items (profile, repo, stall, to check), not per item.
        let mut by_like: HashMap<(String, String, StallKind, bool), Option<Habit>> = HashMap::new();
        let mut habits = HashMap::new();
        for i in &open {
            let owners = matches!(
                i.kind,
                ItemKind::Held | ItemKind::WouldHold | ItemKind::WouldReply
            ) && i.stall != StallKind::Permission
                && !i.always_ask;
            if !owners {
                continue;
            }
            let key = (
                i.profile.clone(),
                crate::fleet::server::assistant::repo_project(&i.project),
                i.stall,
                i.to_check,
            );
            let h = match by_like.get(&key) {
                Some(h) => h.clone(),
                None => {
                    let h = st.habit(i, habit_since)?;
                    by_like.insert(key, h.clone());
                    h
                }
            };
            if let Some(h) = h {
                habits.insert(i.id, h);
            }
        }
        let closed = [
            st.handled_since(since)?,
            st.jobs()?,
            st.answered_since(since)?,
        ];
        Ok((st.paused()?, open, closed, habits))
    })
    .await?;
    let (mut open, mut habits) = (open, habits);
    mark_hooks(&snap, &mut open);
    let mut needs_you = Vec::new();
    let mut to_check = Vec::new();
    // The one item per session that needs the owner: a held item before a would-hold before a
    // would-reply, the newest of its kind (`open` is newest first).
    let rank = |k: ItemKind| match k {
        ItemKind::Held => 0,
        ItemKind::WouldHold => 1,
        _ => 2,
    };
    let mut best: HashMap<&str, (u8, i64)> = HashMap::new();
    for i in open.iter().filter(|i| i.waits()) {
        let r = rank(i.kind);
        let e = best.entry(i.session_id.as_str()).or_insert((r, i.id));
        if r < e.0 {
            *e = (r, i.id);
        }
    }
    let rereads = a.rereads();
    let needing: HashSet<i64> = best.values().map(|&(_, id)| id).collect();
    for i in open {
        let i = brief_shown(&a, i);
        let listed = Listed {
            habit: habits.remove(&i.id),
            reread: rereads.contains(&i.id),
            item: i,
        };
        let i = &listed.item;
        if i.waits() {
            if needing.contains(&i.id) {
                needs_you.push(listed);
            } else {
                to_check.push(listed);
            }
            continue;
        }
        match i.kind {
            // A guess the owner kept is reviewed.
            ItemKind::Guessed if i.outcome == Some(Outcome::Kept) => {}
            ItemKind::Handled => {}
            _ => to_check.push(listed),
        }
    }
    let [handled, jobs, answered] = [handled, jobs, answered].map(|all| {
        let all = all.into_iter().filter(|i| kept(&filter, &i.profile));
        all.map(|i| brief_shown(&a, i)).collect()
    });
    let profile_of: HashMap<String, String> = snap
        .sessions
        .iter()
        .map(|s| (s.info.session_id.clone(), a.policy_for(s, &snap).profile))
        .collect();
    let judging = a
        .brief()
        .judging
        .into_iter()
        .filter(|sid| filter.is_none() || profile_of.get(sid) == filter.as_ref())
        .collect();
    let budgets: Vec<BudgetView> = a
        .budgets()
        .lock()
        .await
        .views(OffsetDateTime::now_utc())
        .into_iter()
        .filter(|b| kept(&filter, &b.profile))
        .collect();
    let mut profiles: BTreeSet<String> = snap
        .machines
        .iter()
        .flat_map(|m| m.profiles.iter().map(|p| p.id.clone()))
        .collect();
    profiles.extend(profile_of.into_values());
    profiles.extend(budgets.iter().map(|b| b.profile.clone()));
    let rules_paths = profiles
        .into_iter()
        .filter(|p| kept(&filter, p))
        .filter_map(|p| a.rules_path(&p).map(|path| (p, path)))
        .collect();
    let (a2, f2) = (a.clone(), filter.clone());
    let sessions = tokio::task::spawn_blocking(move || session_levels(&a2, &snap, &f2))
        .await
        .map_err(|_| store_failed())?
        .map_err(|e| {
            tracing::warn!(error = %e, "assistant route: store failed");
            store_failed()
        })?;
    Ok(Json(Overview {
        enabled: true,
        paused,
        needs_you,
        to_check,
        handled,
        jobs,
        answered,
        judging,
        budgets,
        rules_paths,
        sessions,
    }))
}

/// Blocking: every online session of the filter's profiles with its levels.
fn session_levels(
    a: &Assistant,
    snap: &Snapshot,
    filter: &Option<String>,
) -> anyhow::Result<BTreeMap<String, SessionLevels>> {
    let lookup = Lookup::all(a.store())?;
    let mut out = BTreeMap::new();
    for s in &snap.sessions {
        let policy = a.policy_for(s, snap);
        if !kept(filter, &policy.profile) {
            continue;
        }
        let stored = a
            .store()
            .setting(&Scope::Session(s.info.session_id.clone()))?
            .and_then(|v| v.level);
        let (level, care) = lookup.resolve(s, &policy);
        out.insert(
            s.info.session_id.clone(),
            SessionLevels {
                level,
                stored,
                max_level: policy.max_level,
                care,
            },
        );
    }
    Ok(out)
}

// ---- GET /fleet/v1/assistant/items/{id} ----

/// The item. An open one whose profile keeps no text, and whose text the server no longer has
/// in memory, gets its question and links fetched live with a peek: returned, never stored.
async fn item_get(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let mut item = load(&a, id).await?;
    if !item.text_stored && a.item_text(id).is_none() && item.resolution.is_none() {
        if let Some((s, peek)) = live_peek(&state, &a, &item).await {
            item.question = shown_question(&s, &peek, item.stall);
            let first = item.brief.as_ref().and_then(|b| b.look_first.clone());
            let first = first.as_deref();
            (item.looks, item.question_at) = looks_of(&s, &peek, item.stall, first);
            item.asked = asked_of(&s, &peek, item.stall);
            let said = item.question.as_deref().into_iter();
            let (brief, asked) = (item.brief.as_ref(), item.asked.as_ref());
            let known = run::known_numbers(&s, Some(&peek));
            let (profile, project) = (item.profile.clone(), item.project.clone());
            let set = db(&a, move |st| st.trackers_of(&profile, &project)).await?;
            let numbers = (&known[..], &set[..]);
            name_numbers(
                &mut item.looks,
                &s.info.project,
                numbers,
                said,
                brief,
                asked,
            );
        }
    }
    mark_hooks(&state.snapshot(), [&mut item]);
    Ok(Json(item))
}

/// Say on each open item whether a hook waits beside its dialog.
fn mark_hooks<'a>(snap: &Snapshot, items: impl IntoIterator<Item = &'a mut Item>) {
    let waiting: HashSet<String> = (snap.sessions.iter())
        .filter_map(|s| {
            let id = s.info.dialog_hook.as_deref()?;
            Some(stall::dialog_of(&s.info.session_id, id))
        })
        .collect();
    for i in items {
        i.hook = i.resolution.is_none() && waiting.contains(&i.fingerprint);
    }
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
        salt: state.assistant.as_ref().map(|a| a.salt.clone()),
    };
    match state
        .call_quietly(&s.machine, command, state.settings.command_wait)
        .await
    {
        Ok(r) if r.ok => r.peek.map(|p| (s, p)),
        _ => None,
    }
}

/// Whether the owner's words would answer `item` as its session stands ([`stall::still_at`]).
fn stands_at(s: &FleetSession, peek: &Peek, item: &Item) -> bool {
    let place = item.place.as_deref();
    stall::still_at(s, peek, item.stall, &item.fingerprint, place)
}

/// The item's session now, with a quiet peek of its machine. None when the session is
/// not online, is `off` (never read), the peek fails, or the session has moved on from the
/// item's stall (its question now is not this item's).
async fn live_peek(
    state: &Shared,
    a: &Arc<Assistant>,
    item: &Item,
) -> Option<(FleetSession, Peek)> {
    let snap = state.snapshot();
    let s = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == item.session_id)?
        .clone();
    let a2 = a.clone();
    let (level, _) = tokio::task::spawn_blocking(move || a2.setting_for(&s, &snap))
        .await
        .ok()?;
    if level == Level::Off {
        return None;
    }
    let Some((s, peek)) = peek_session(state, &item.session_id).await else {
        tracing::debug!(item = item.id, "assistant: live question unavailable");
        return None;
    };
    if !stands_at(&s, &peek, item) {
        tracing::debug!(
            item = item.id,
            "assistant: session moved on; no live question"
        );
        return None;
    }
    Some((s, peek))
}

// ---- POST /fleet/v1/assistant/items/{id}/answer ----

#[derive(Deserialize)]
struct AnswerRequest {
    #[serde(default)]
    text: String,
    /// In place of `text`: an answer for each question of the item's dialog, but for those the
    /// owner skips.
    #[serde(default)]
    answers: Vec<DialogAnswer>,
    /// Images that go with the words, as with a plain reply.
    #[serde(default)]
    images: Vec<PastedImage>,
    /// Send even though the session has moved on from the item's stall.
    #[serde(default)]
    force: bool,
}

/// The item once it is answered, and how that went to the session.
#[derive(Serialize)]
struct Answered {
    #[serde(flatten)]
    item: Item,
    /// `answers`: each question of its dialog got its own. `message`: as one text, which a dialog
    /// takes as the answer to its first question. `kept`: nothing was sent, only noted.
    sent_as: &'static str,
    /// What went in front of the owner's words, so that the session knows which question they
    /// answer: it had gone on since it asked.
    #[serde(skip_serializing_if = "Option::is_none")]
    in_front: Option<String>,
}

const AS_ANSWERS: &str = "answers";
const AS_MESSAGE: &str = "message";
const KEPT: &str = "kept";

/// What goes to the session: the words, or an answer to each question, which are the words where no
/// hook takes them.
struct Words {
    text: String,
    /// The question, where they go to a session that went on since ([`about_job`]).
    front: Option<String>,
    images: Vec<PastedImage>,
    answers: Vec<DialogAnswer>,
    /// The dialog they are for alone, where that is known, and whether `answers` fit it: they then
    /// go to its hook, if one waits.
    dialog: Option<String>,
    in_dialog: bool,
    /// The machine of the session that passes them on, where they don't come from a view. When the
    /// dialog can't have them they are then not sent, in place of going as a message.
    passed_by: Option<String>,
}

/// Send the owner's own words to the session, then resolve the item `Answered` (first wins).
/// Only while the session still stands at the item's stall (its fingerprint), unless `force`.
/// When the item has a reply the assistant would have sent or suggested, a compare runs in the
/// background and records whether the two matched. A failed send leaves the item open.
async fn answer(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Bytes,
) -> Result<Json<Answered>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let mut req: AnswerRequest = json_body(&body, r#"{"text": "your answer"}"#)?;
    if req.answers.is_empty() {
        not_blank(&req.text, "an answer")?;
    } else if !req.text.trim().is_empty() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "send \"text\" or \"answers\", not both",
        ));
    }
    let claim = Claim::take(&a, id)?;
    let item = load(&a, id).await?;
    let asks_first = |label: &String| {
        let dialog = item.brief.iter().flat_map(|b| &b.dialog);
        let mut options = dialog.flat_map(|q| &q.options);
        options.any(|o| o.means == Some(OptionMeans::Ask) && o.label == *label)
    };
    if asks_first(&req.text) || req.answers.iter().any(|a| a.picked.iter().any(asks_first)) {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "that is no answer: have the session asked (the item's \"ask\") for what is missing",
        ));
    }
    if item.resolution.is_some() && item.later.is_some() {
        let task = tokio::spawn(answer_job(state.clone(), a.clone(), item, req, claim));
        return match task.await {
            Ok(r) => r.map(Json),
            Err(_) => Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the answer failed",
            )),
        };
    }
    if item.resolution.is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that item is already resolved",
        ));
    }
    let (machine, policy, _) = holder(&state, &a, &item.session_id)?;
    let (mut dialog, mut in_dialog) = (None, false);
    // What it asks, as far as its item says: the names of its questions.
    let mut asks: Vec<Question> = (item.asked.iter().flat_map(|a| &a.dialog))
        .map(|q| Question {
            question: q.question.clone(),
            header: q.header.clone(),
            multi_select: q.multi_select,
            ..Question::default()
        })
        .collect();
    if asks.is_empty() {
        asks = asks_of(&item);
    }
    let is_last = |s: &FleetSession, p: &Peek| {
        let place = item.place.as_deref();
        stall::is_last_said(s, p, item.stall, &item.fingerprint, place)
    };
    let mut last = false;
    if req.force {
        // Where that can't be told, the question goes along.
        let look = peek_session(&state, &item.session_id);
        let now = tokio::time::timeout(OWNER_PEEK_WAIT, look).await;
        if let Some((s, p)) = now.ok().flatten() {
            last = is_last(&s, &p);
            // Whatever is open now takes it, and nothing that opens after this.
            dialog = stall::expects(&s, &p);
        }
    } else {
        match peek_session(&state, &item.session_id).await {
            Some((s, p)) if stands_at(&s, &p, &item) => {
                last = is_last(&s, &p);
                dialog = stall::expects(&s, &p);
                if let (Some(q), false) = (stall::open_dialog(&p), req.answers.is_empty()) {
                    let names = req.answers.iter_mut().map(|a| &mut a.question);
                    own_names((&s, &p), item.stall, &q.questions, names);
                    dialog::places(&q.questions, &req.answers)
                        .map_err(|e| ApiError::new(StatusCode::BAD_REQUEST, e))?;
                    (asks, in_dialog) = (q.questions.clone(), true);
                }
            }
            // It goes with its question, or not at all.
            Some((s, p))
                if about_job(&item).is_some()
                    && run::only_others_since(&a, &s, &p, &item).await =>
            {
                dialog = stall::expects(&s, &p);
            }
            Some(_) => {
                tracing::info!(item = id, "assistant: answer refused, session moved on");
                return Err(moved_on());
            }
            None => {
                return Err(ApiError::new(
                    StatusCode::CONFLICT,
                    "couldn't check the session before sending: send with \"force\": true \
                     to answer anyway",
                ))
            }
        }
    }
    let words = Words {
        front: about_job(&item).filter(|_| !last),
        text: match req.answers.is_empty() {
            true => req.text,
            false => dialog::as_text(&asks, &req.answers),
        },
        images: req.images,
        answers: req.answers,
        dialog,
        in_dialog,
        passed_by: None,
    };
    not_blank(&words.text, "an answer")?;
    // Its own task, so a view that disconnects mid-send can't leave a delivered reply
    // unrecorded. The claim goes with it.
    let task = tokio::spawn(deliver_answer(
        state.clone(),
        a.clone(),
        item,
        machine,
        policy,
        words,
        claim,
    ));
    match task.await {
        Ok(r) => r.map(Json),
        Err(_) => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the answer failed",
        )),
    }
}

/// The questions the assistant made of what the item's session wrote.
fn asks_of(item: &Item) -> Vec<Question> {
    let dialog = item.brief.iter().flat_map(|b| &b.dialog);
    let of = dialog.map(|q| Question {
        question: q.question.clone(),
        header: Some(q.header.clone()).filter(|h| !h.is_empty()),
        multi_select: q.multi_select,
        ..Question::default()
    });
    of.collect()
}

/// What goes in front of an answer to a job put off before, or to a question that its session went on
/// from, so that it knows of what it is:
/// the question it asked, in its words where the item has those, else what the job is.
fn about_job(item: &Item) -> Option<String> {
    let some = |t: &str| Some(t.trim().to_owned()).filter(|t| !t.is_empty());
    let asked = item.asked.as_ref();
    let own = asked.filter(|a| !a.dialog.is_empty()).map(|a| {
        let all = a.dialog.iter().map(|q| q.question.trim());
        all.collect::<Vec<_>>().join(" ")
    });
    let question = item.question.as_deref();
    let own = own.or_else(|| asked?.quote.clone()).or_else(|| {
        let text = asked.map_or("", |a| a.text.as_str());
        question
            .filter(|q| decision::has_sentence(text, q))
            .map(str::to_owned)
    });
    if let Some(q) = own.as_deref().and_then(some) {
        return Some(format!("You asked: \"{q}\""));
    }
    let brief = item.brief.as_ref();
    let what = brief.and_then(|b| b.job_what.as_deref()?.into());
    let what = what.or(question).or(brief.and_then(|b| b.topic.as_deref()));
    Some(format!(
        "About what you asked of me before ({}):",
        some(what?)?
    ))
}

/// The owner comes back to a job they had put off: a bare `later` again keeps it listed and is not
/// sent; anything else goes to its session, with what it asked then in front, and takes the job
/// off unless it puts it off once more. Refused where nothing says what the job was, and while a dialog or permission prompt is open there, which would take it as its own
/// answer.
async fn answer_job(
    state: Shared,
    a: Arc<Assistant>,
    item: Item,
    req: AnswerRequest,
    _claim: Claim,
) -> Result<Answered, ApiError> {
    let (id, now) = (item.id, now_ms());
    let text = match req.answers.is_empty() {
        true => req.text,
        false => dialog::as_text(&asks_of(&item), &req.answers),
    };
    not_blank(&text, "an answer")?;
    let brief = item.brief.clone().unwrap_or_default();
    let later = dialogs::puts_off(&brief, &req.answers, &text).then(|| SaidAt {
        at: now,
        text: text.clone(),
    });
    let said = match req.answers.is_empty() {
        true => text.as_str(),
        false => "",
    };
    let bare = req.images.is_empty() && dialogs::only_later(&req.answers, said);
    if let Some(later) = later.clone().filter(|_| bare) {
        db(&a, move |st| st.set_later(id, Some(&later))).await?;
        changed(&state, &a);
        return Ok(Answered {
            item: load(&a, id).await?,
            sent_as: KEPT,
            in_front: None,
        });
    }
    sayable(&req.answers)?;
    let (machine, _, _) = holder(&state, &a, &item.session_id)?;
    let Some((s, peek)) = peek_session(&state, &item.session_id).await else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "couldn't check the session before sending",
        ));
    };
    if stall::prompt_open(&s, &peek) || stall::open_dialog(&peek).is_some() {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "a dialog or permission prompt is open there: answer that first",
        )
        .coded(Refusal::Dialog.as_str()));
    }
    let Some(about) = about_job(&item) else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "nothing says any more what this job was: tell the session itself",
        ));
    };
    let words = format!("{about}\n\n{text}");
    let at = now;
    let before = a.owner_answered(&item.session_id, at, &item.fingerprint);
    note_answer(&a, asking(&item), &words, at).await?;
    let to = stall::expects(&s, &peek);
    let sent = send_reply(&state, &machine, &item.session_id, (words, req.images), to).await;
    let queued = match sent {
        Err(e) if e.code() == Some(QUEUED) => Some(e),
        Err(e) => {
            if e.code() == Some(Refusal::MovedOn.as_str()) {
                a.take_back_reply(&item.session_id, &item.fingerprint, at, before);
            }
            forget_refused(&a, asking(&item), at, &e).await?;
            return Err(e);
        }
        Ok(()) => None,
    };
    let entry = owner_entry(&item, "answered", format!("You answered: {text}"), now);
    let (waits, answers) = (queued.is_some(), req.answers);
    db(&a, move |st| {
        st.set_later(id, later.as_ref())?;
        st.set_owner_text(id, &text)?;
        st.set_answers(id, &answers)?;
        if waits {
            st.set_queued(id)?;
        }
        st.log(&entry)
    })
    .await?;
    tracing::info!(
        item = id,
        "assistant: owner answered for a job they had put off"
    );
    changed(&state, &a);
    match queued {
        Some(e) => Err(e),
        None => Ok(Answered {
            item: load(&a, id).await?,
            sent_as: AS_MESSAGE,
            in_front: Some(about),
        }),
    }
}

/// A question by its session and its fingerprint, which it has with or without an item.
type Asking<'a> = (&'a str, &'a str);

fn asking(item: &Item) -> Asking<'_> {
    (&item.session_id, &item.fingerprint)
}

/// `text` goes to the session at `at` as the owner's answer to that question: no word on its others.
async fn note_answer(
    a: &Arc<Assistant>,
    (sid, fp): Asking<'_>,
    text: &str,
    at: u64,
) -> Result<(), ApiError> {
    let (sid, fp) = (sid.to_owned(), fp.to_owned());
    let text = text.to_owned();
    db(a, move |st| st.note_answer(&sid, &fp, &text, at)).await
}

/// That answer went nowhere, unless it waits there or may have arrived.
async fn forget_refused(
    a: &Arc<Assistant>,
    (sid, fp): Asking<'_>,
    at: u64,
    e: &ApiError,
) -> Result<(), ApiError> {
    if e.code() == Some(QUEUED) || e.0 == StatusCode::GATEWAY_TIMEOUT {
        return Ok(());
    }
    let (sid, fp) = (sid.to_owned(), fp.to_owned());
    db(a, move |st| st.forget_answer(&sid, &fp, at)).await
}

/// An answer of the owner's on its way to a question, noted before it goes.
struct Noted {
    at: u64,
    /// When they last replied before it, there and to this question.
    before: RepliedBefore,
    /// Whether the question was looked at.
    seen: bool,
}

impl Noted {
    async fn new(a: &Arc<Assistant>, to: Asking<'_>) -> Result<Noted, ApiError> {
        let (sid, fp) = to;
        // Marked before sending, so the loop's check before its own send sees the owner's reply
        // while it is in flight. A send that may have failed only holds the assistant back for a
        // while.
        let at = now_ms();
        let before = a.owner_answered(sid, at, fp);
        // Before it goes: a look at the session meanwhile, or after it, doesn't list it once more.
        let fp = fp.to_owned();
        let seen = db(a, move |st| {
            let seen = st.seen(&fp)?;
            if !seen {
                st.mark_seen(&fp, at)?;
            }
            Ok(seen)
        })
        .await?;
        // Through the dialog it is no message there.
        note_answer(a, to, "", at).await?;
        Ok(Noted { at, before, seen })
    }

    /// It was not taken, for `e`: what that says did not go is as it was before.
    async fn failed(
        &self,
        state: &Shared,
        a: &Arc<Assistant>,
        to: Asking<'_>,
        e: &ApiError,
    ) -> Result<(), ApiError> {
        forget_refused(a, to, self.at, e).await?;
        if !self.seen && e.code() != Some(QUEUED) {
            // Still open, to be read as before.
            let fp = to.1.to_owned();
            db(a, move |st| st.forget_seen(&fp)).await?;
        }
        if [StatusCode::CONFLICT, StatusCode::BAD_REQUEST].contains(&e.0) {
            // Nothing went there, and what is open now is not to wait for the owner to be quiet.
            a.take_back_reply(to.0, to.1, self.at, self.before);
            changed(state, a);
        }
        Ok(())
    }
}

/// The code of an answer that may only go into its dialog, where nothing takes it there.
pub(super) const HOOKLESS: &str = "no_hook";

fn hookless() -> ApiError {
    ApiError::new(StatusCode::CONFLICT, NO_HOOK).coded(HOOKLESS)
}

/// Hand the owner's `answers`, which a session on the machine `from` passes on, to the open dialog
/// `id` of `s`, which asks `asked`: through the hook that waits beside it, as the one text that a
/// dialog of one question takes without one, or not at all ([`HOOKLESS`]). With the assistant on it is
/// noted, and the dialog's open item answered, as from a view.
pub(super) async fn answer_dialog(
    state: &Shared,
    from: &str,
    s: &FleetSession,
    id: &str,
    asked: &[Question],
    answers: Vec<DialogAnswer>,
) -> Result<(), ApiError> {
    let (state, s, id) = (state.clone(), s.clone(), id.to_owned());
    let from = from.to_owned();
    let text = dialog::as_text(asked, &answers);
    // Its own task: a caller that goes away can't leave a delivered answer unrecorded.
    let task = tokio::spawn(async move {
        let sid = s.info.session_id.clone();
        let sent = async |id: &str, answers: &[DialogAnswer]| match send_answers(
            &state,
            &s.machine,
            &sid,
            (answers, &[]),
            Its::passed_on(id),
        )
        .await
        {
            Ok(true) => Ok(()),
            Ok(false) => Err(hookless()),
            Err(e) => Err(e),
        };
        let Some(a) = state.assistant.clone() else {
            return sent(&id, &answers).await;
        };
        let fp = stall::dialog_of(&sid, &id);
        let of = sid.clone();
        let open = db(&a, move |st| st.open_items_for_session(&of)).await?;
        let its = |i: &&Item| run::about_a_stall(i.kind) && i.fingerprint == fp;
        if let Some(item) = open.iter().find(its) {
            let claim = Claim::take(&a, item.id)?;
            let item = load(&a, item.id).await?;
            // Else it was answered just now, which the machine will say.
            if item.resolution.is_none() {
                let policy = a.policy_for(&s, &state.snapshot());
                let words = Words {
                    text,
                    front: None,
                    images: Vec::new(),
                    answers,
                    dialog: Some(id),
                    in_dialog: true,
                    passed_by: Some(from),
                };
                let machine = s.machine.clone();
                let done = deliver_answer(state.clone(), a, item, machine, policy, words, claim);
                return done.await.map(drop);
            }
        }
        // Nothing lists it (yet): the session's other questions hear of it all the same.
        let to = (sid.as_str(), fp.as_str());
        let noted = Noted::new(&a, to).await?;
        let r = sent(&id, &answers).await;
        match &r {
            Ok(()) => changed(&state, &a),
            Err(e) => noted.failed(&state, &a, to, e).await?,
        }
        r
    });
    task.await.unwrap_or_else(|_| {
        Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "the answer failed",
        ))
    })
}

/// Send the answer and record it; the compare starts in the background.
async fn deliver_answer(
    state: Shared,
    a: Arc<Assistant>,
    item: Item,
    machine: String,
    policy: ProfilePolicy,
    words: Words,
    _claim: Claim,
) -> Result<Answered, ApiError> {
    let Words {
        text,
        front,
        images,
        answers,
        dialog,
        in_dialog,
        passed_by,
    } = words;
    let id = item.id;
    let with_images = !images.is_empty();
    let noted = Noted::new(&a, asking(&item)).await?;
    let at = noted.at;
    let sid = &item.session_id;
    let by_question = match &dialog {
        Some(d) if in_dialog => {
            let its = match passed_by {
                Some(_) => Its::passed_on(d),
                None => Its::only(d),
            };
            send_answers(&state, &machine, sid, (&answers, &images), its).await
        }
        _ => Ok(false),
    };
    let sent = match by_question {
        Ok(false) if passed_by.is_some() => Err(hookless()),
        Ok(false) => match sayable(&answers) {
            Ok(()) => {
                let said = match &front {
                    Some(front) => format!("{front}\n\n{text}"),
                    None => text.clone(),
                };
                note_answer(&a, asking(&item), &said, at).await?;
                let words = (said, images);
                let sent = send_reply(&state, &machine, sid, words, dialog).await;
                sent.map(|()| AS_MESSAGE)
            }
            Err(e) => Err(e),
        },
        sent => sent.map(|_| AS_ANSWERS),
    };
    if let Err(e) = &sent {
        noted.failed(&state, &a, asking(&item), e).await?;
    }
    // With the session, though that did not start: a second answer would go after this one.
    let (sent_as, queued) = match sent {
        Err(e) if e.code() == Some(QUEUED) => (AS_MESSAGE, Some(e)),
        sent => (sent?, None),
    };
    let resolved = record_answer(&a, &item, &text, passed_by.as_deref(), queued.is_some()).await?;
    if resolved {
        let brief = item.brief.clone().unwrap_or_default();
        let later = dialogs::puts_off(&brief, &answers, &text).then(|| SaidAt {
            at,
            text: text.clone(),
        });
        // Words to a decision of one question are the answer to that.
        let answers = match answers.is_empty() {
            true => dialogs::answers(&brief.dialog, &text),
            false => answers,
        };
        db(&a, move |st| {
            if !answers.is_empty() {
                st.set_answers(id, &answers)?;
            }
            if let Some(later) = later {
                st.set_later(id, Some(&later))?;
            }
            Ok(())
        })
        .await?;
    }
    tracing::info!(item = id, resolved, "assistant: owner answered");
    // How right the assistant was goes by what the owner says themselves: only they raise a level.
    let own = resolved && passed_by.is_none();
    // With an image it is more than the assistant's own words, whatever those are.
    let agreed = own && !with_images && agreed_with(&a, &item, &text).await;
    changed(&state, &a);
    let compares = matches!(
        item.kind,
        ItemKind::WouldReply | ItemKind::Held | ItemKind::WouldHold
    );
    if let (true, true, false, Some(would)) = (
        own,
        compares,
        agreed,
        item.reply.clone().filter(|r| !r.trim().is_empty()),
    ) {
        tokio::spawn(compare(
            state.clone(),
            a.clone(),
            item.clone(),
            policy,
            text,
            would,
        ));
    }
    match queued {
        Some(e) => Err(e),
        None => Ok(Answered {
            item: load(&a, id).await?,
            sent_as,
            in_front: front.filter(|_| sent_as == AS_MESSAGE),
        }),
    }
}

/// An answer to a would-reply in its own words (the owner agreed to it, `tab` on the card): the
/// owner's "would have been right", as `k` records it, with no compare run. Returns whether it
/// was that.
async fn agreed_with(a: &Arc<Assistant>, item: &Item, text: &str) -> bool {
    let same = item.kind == ItemKind::WouldReply
        && item
            .reply
            .as_deref()
            .is_some_and(|r| !r.trim().is_empty() && answer_key(r) == answer_key(text));
    if !same {
        return false;
    }
    // Only when it has no outcome yet: one the owner gave by hand (`w`) stands.
    let id = item.id;
    let done = db(a, move |st| {
        st.set_compared(id, Outcome::Matched, Some(false))
    })
    .await;
    if matches!(done, Ok(true)) {
        tracing::info!(item = id, "assistant: owner sent the would-reply as it was");
    }
    done.is_ok()
}

/// Resolve `item` as answered with the owner's `text` (first wins, but an answer beats a sweep
/// that closed it as resolved without you), keep the text where the profile allows, and log it.
/// Returns whether it was resolved now.
/// `passed_by`: the machine of the session that passed it on, for an answer that isn't from a view.
/// `queued`: the words wait there until the session starts.
async fn record_answer(
    a: &Arc<Assistant>,
    item: &Item,
    text: &str,
    passed_by: Option<&str>,
    queued: bool,
) -> Result<bool, ApiError> {
    let id = item.id;
    let now = now_ms();
    let said = match passed_by {
        Some(m) => format!("You answered, through a session on {m}: {text}"),
        None => format!("You answered: {text}"),
    };
    let entry = owner_entry(item, "answered", said, now);
    let owner_text = text.to_string();
    let fp = item.fingerprint.clone();
    db(a, move |st| {
        let mut resolved = st.resolve_open(id, Resolution::Answered, now)?;
        if !resolved
            && st
                .item(id)?
                .is_some_and(|i| i.resolution == Some(Resolution::ResolvedWithoutYou))
        {
            // The sweep saw the session move on (our reply) and closed it first.
            st.resolve(id, Resolution::Answered, now)?;
            resolved = true;
        }
        if resolved {
            st.mark_seen(&fp, now)?;
            st.set_owner_text(id, &owner_text)?;
            if queued {
                st.set_queued(id)?;
            }
            st.log(&entry)?;
        }
        Ok(resolved)
    })
    .await
}

// ---- POST /fleet/v1/assistant/items/{id}/ask ----

/// The session is not asked: `why`, for a view to go by, and in words.
fn not_asked(why: Refusal, said: &str) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, said).coded(why.as_str())
}

/// [`not_asked`] for something that stays so for this question: the item says so from now on.
async fn barred(state: &Shared, a: &Arc<Assistant>, id: i64, why: Refusal, said: &str) -> ApiError {
    if let Err(e) = db(a, move |st| st.bar_ask(id, why)).await {
        return e;
    }
    changed(state, a);
    not_asked(why, said)
}

/// The owner has the session asked for what its question lacks: the fixed text of
/// [`ask::message`], sent as from the assistant, never as an answer. Refused where the assistant
/// itself may not ask: twice for a question, with a dialog or permission prompt open, in a
/// session the owner drives or has open, at `off`, and once the session has moved on.
async fn ask_session(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let claim = Claim::take(&a, id).map_err(|e| e.coded(Refusal::Busy.as_str()))?;
    let item = load(&a, id).await?;
    if item.resolution.is_some() {
        return Err(not_asked(Refusal::MovedOn, "that item is already resolved"));
    }
    match item.ask.as_ref().map(|k| k.state) {
        Some(AskState::Offered) => {}
        Some(AskState::Barred) => {
            let why = item.ask.as_ref().and_then(|k| k.why);
            return Err(not_asked(
                why.unwrap_or(Refusal::Other),
                "that session can't be asked: it can't take a message now, or it was asked once \
                 already",
            ));
        }
        Some(_) => return Err(not_asked(Refusal::Asked, "that session was asked already")),
        None => {
            return Err(not_asked(
                Refusal::MovedOn,
                "nothing is missing from that question",
            ))
        }
    }
    let (machine, _, _) =
        holder(&state, &a, &item.session_id).map_err(|e| e.coded(Refusal::Unreachable.as_str()))?;
    let Some((s, peek)) = peek_session(&state, &item.session_id).await else {
        return Err(not_asked(
            Refusal::Unreachable,
            "couldn't check the session before asking it",
        ));
    };
    let typed = owner_typed_at(&a, &item.session_id, peek.last_user_at).await;
    let dialog = stall::expects(&s, &peek);
    if !stands_at(&s, &peek, &item) {
        return Err(not_asked(Refusal::MovedOn, "the session has moved on"));
    }
    // Woken by work of its own, with nothing said since. It is no dialog, and it will stop again.
    if s.info.state == SessionState::Working && peek.question.is_none() {
        return Err(not_asked(
            Refusal::Working,
            "that session is working again: ask it once it has stopped",
        ));
    }
    // Its dialog can take words that say they are no answer, where a hook waits beside it.
    let open = stall::open_dialog(&peek).map(|q| q.questions.as_slice());
    let through = match open {
        Some([q]) if run::one_dialog_waits(&s, &item.fingerprint) => Some(q.question.clone()),
        _ => None,
    };
    match stall::askable(&s, &peek, item.stall) {
        Askable::Yes => {}
        Askable::No(Some(Refusal::Dialog)) if through.is_some() => {}
        Askable::No(Some(Refusal::Dialog)) => {
            let said =
                "a dialog or permission prompt is open there: a message would count as its answer";
            return Err(barred(&state, &a, id, Refusal::Dialog, said).await);
        }
        Askable::No(why) => {
            return Err(not_asked(
                why.unwrap_or(Refusal::Other),
                "that session can't take a message now",
            ))
        }
    }
    if peek.attached {
        return Err(not_asked(
            Refusal::Attached,
            "that session is open in a terminal: ask it there",
        ));
    }
    // Read last, on the state it would be sent in.
    let (a2, snap, sid) = (a.clone(), state.snapshot(), item.session_id.clone());
    let (level, driving) = tokio::task::spawn_blocking(move || {
        let driving = a2.store().driving(&sid).unwrap_or(true);
        (a2.setting_for(&s, &snap).0, driving)
    })
    .await
    .map_err(|_| store_failed())?;
    if level == Level::Off {
        return Err(not_asked(
            Refusal::Off,
            "the assistant is off for that session",
        ));
    }
    if driving {
        return Err(not_asked(
            Refusal::Driving,
            "you are driving that session: ask it there",
        ));
    }
    // Its own task, as an answer's: a view that disconnects can't leave a sent ask unrecorded.
    let (state, a) = (state.clone(), a.clone());
    let to = (machine, dialog, through);
    let task = tokio::spawn(deliver_ask(state, a, item, to, typed, claim));
    match task.await {
        Ok(r) => r.map(Json),
        Err(_) => Err(ApiError::new(
            StatusCode::INTERNAL_SERVER_ERROR,
            "asking the session failed",
        )),
    }
}

/// Mark the item as waiting, so no one else asks, and send. One that may have arrived stays so;
/// one that did not can be asked again. `typed`: when the owner last typed in the session. Until
/// they write there it is asked once, whichever item holds the question. `through`: the question of
/// the open dialog that takes it, as words that say they are no answer.
async fn deliver_ask(
    state: Shared,
    a: Arc<Assistant>,
    item: Item,
    (machine, dialog, through): (String, Option<String>, Option<String>),
    typed: Option<u64>,
    _claim: Claim,
) -> Result<Item, ApiError> {
    let (id, at) = (item.id, now_ms());
    let wrote = typed.max(a.owner_replied_at(&item.session_id));
    let begun = db(&a, move |st| st.begin_ask(id, at, wrote)).await?;
    let Some((begun, text)) = begun.and_then(|b| ask::message(&b.missing).map(|t| (b, t))) else {
        let said = "that session was asked already";
        return Err(barred(&state, &a, id, Refusal::Asked, said).await);
    };
    let sid = &item.session_id;
    let sent = match (through, &dialog) {
        (Some(question), Some(d)) => {
            let words = [DialogAnswer {
                question,
                words: Some(text),
                ..DialogAnswer::default()
            }];
            match send_answers(&state, &machine, sid, (&words, &[]), Its::only(d)).await {
                Ok(true) => Ok(()),
                Ok(false) => {
                    let of = sid.clone();
                    db(&a, move |st| st.take_back_ask(&of, at)).await?;
                    let said = "a dialog is open there that takes no words now";
                    return Err(barred(&state, &a, id, Refusal::Dialog, said).await);
                }
                Err(e) if e.code() == Some(FIRST) => Err(moved_on()),
                Err(e) => Err(e),
            }
        }
        _ => send_reply(&state, &machine, sid, (text, Vec::new()), dialog).await,
    };
    if let Err(e) = &sent {
        if e.0 != StatusCode::GATEWAY_TIMEOUT && e.code() != Some(QUEUED) {
            let sid = item.session_id.clone();
            db(&a, move |st| st.take_back_ask(&sid, at)).await?;
            changed(&state, &a);
            let e = sent.unwrap_err();
            return Err(if e.code() == Some(Refusal::MovedOn.as_str()) {
                not_asked(Refusal::MovedOn, "the session has moved on")
            } else {
                e.coded(Refusal::Unreachable.as_str())
            });
        }
    }
    a.note_sent(&item.session_id, now_ms());
    let said = format!(
        "You had the session asked for {}",
        ask::listed(&begun.missing)
    );
    let entry = owner_entry(&item, "asked", said, now_ms());
    db(&a, move |st| st.log(&entry)).await?;
    tracing::info!(item = id, "assistant: owner had the session asked");
    changed(&state, &a);
    sent?;
    load(&a, id).await
}

// ---- the owner's reply through the generic reply route ----

/// A would-reply the owner is about to answer through the generic reply route (a view's
/// reply, the phone app): the session still stands at its stall. Its text (in memory only for a
/// profile that keeps none) goes to the compare.
pub(super) struct PendingAnswer {
    item: Item,
    policy: ProfilePolicy,
}

/// Before the owner's reply to `session_id` goes out: the session's open would-reply, when the
/// session still stands at its stall (its fingerprint, from a quiet peek of its own machine).
/// `None` when there is none, the session is `off` (never read), or the peek fails or shows it
/// has moved on. Only called with a reply on its way, so a session without a would-reply costs
/// one store read.
pub(super) async fn before_owner_reply(
    state: &Shared,
    a: &Arc<Assistant>,
    session_id: &str,
) -> Option<PendingAnswer> {
    let sid = session_id.to_string();
    let open = db(a, move |st| st.open_items_for_session(&sid))
        .await
        .ok()?;
    let item = open.into_iter().find(|i| i.kind == ItemKind::WouldReply)?;
    let snap = state.snapshot();
    let s = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == session_id)?
        .clone();
    let (a2, s2, snap2) = (a.clone(), s.clone(), snap.clone());
    let (level, _) = tokio::task::spawn_blocking(move || a2.setting_for(&s2, &snap2))
        .await
        .ok()?;
    if level == Level::Off {
        return None;
    }
    let policy = a.policy_for(&s, &snap);
    let Ok(peeked) = tokio::time::timeout(OWNER_PEEK_WAIT, peek_session(state, session_id)).await
    else {
        tracing::debug!(
            item = item.id,
            "assistant: peek too slow, reply not compared"
        );
        return None;
    };
    let (s, peek) = peeked?;
    if !stands_at(&s, &peek, &item) {
        tracing::debug!(
            item = item.id,
            "assistant: owner reply after the session moved on"
        );
        return None;
    }
    let mut item = a.with_text(item);
    if item.question.as_deref().is_none_or(|q| q.trim().is_empty()) {
        // In memory only: a profile that keeps no text after a restart.
        item.question = shown_question(&s, &peek, item.stall);
    }
    Some(PendingAnswer { item, policy })
}

/// The owner's reply went out (`queued`: it goes once the session starts): resolve the would-reply as answered and compare the two in the
/// background, as an answer from the Assistant card does.
pub(super) fn after_owner_reply(
    state: &Shared,
    a: &Arc<Assistant>,
    pending: PendingAnswer,
    text: String,
    queued: bool,
) {
    let (state, a) = (state.clone(), a.clone());
    tokio::spawn(async move {
        let PendingAnswer { item, policy } = pending;
        let Ok(resolved) = record_answer(&a, &item, &text, None, queued).await else {
            return;
        };
        tracing::info!(
            item = item.id,
            resolved,
            "assistant: owner replied to a would-reply"
        );
        let agreed = resolved && agreed_with(&a, &item, &text).await;
        changed(&state, &a);
        if let (true, false, Some(would)) = (
            resolved,
            agreed,
            item.reply.clone().filter(|r| !r.trim().is_empty()),
        ) {
            compare(state, a, item, policy, text, would).await;
        }
    });
}

/// Whether the owner's answer matches what the assistant would have said, recorded as the item's
/// outcome. Runs only on the machine holding the session, whose agent runs it in the session's
/// own profile; skipped (no outcome) when the item has no question, when that machine is
/// offline or can't judge, or when the profile's budget is paused.
async fn compare(
    state: Shared,
    a: Arc<Assistant>,
    item: Item,
    policy: ProfilePolicy,
    owner_text: String,
    would_text: String,
) {
    let id = item.id;
    // A no-store item after a restart has no question left: nothing to weigh the answers by.
    let Some(question) = item.question.clone().filter(|q| !q.trim().is_empty()) else {
        tracing::info!(item = id, "assistant: compare skipped, no question");
        return;
    };
    let Some(machine) = state.registry().holder(&item.session_id, Instant::now()) else {
        tracing::info!(item = id, "assistant: compare skipped, session offline");
        return;
    };
    let now = OffsetDateTime::now_utc();
    if let Err(why) = a.take_run(&policy, now).await {
        tracing::info!(item = id, why = %why, "assistant: compare skipped");
        return;
    }
    let timeout = a.cfg().judge_timeout;
    let command = Command::Compare {
        session_id: item.session_id.clone(),
        question,
        owner_text,
        would_text,
        model: policy.model_for(item.care).map(str::to_owned),
        timeout_secs: Some(u32::try_from(timeout.as_secs()).unwrap_or(u32::MAX)),
    };
    let result = state.call(&machine, command, timeout + JUDGE_SLACK).await;
    if let Err(CallError::Enqueue(_)) = &result {
        // Never queued, so never run: the run goes back to the budget.
        a.refund_run(&policy, now).await;
    }
    let verdict = match result {
        Ok(r) if r.ok => r.compare.map(|c| {
            let outcome = if c.matched {
                Outcome::Matched
            } else {
                Outcome::Differed
            };
            // Not given (an older agent): not known, and never counted toward a raise.
            (outcome, c.owner_ask_type.map(|t| t.always_ask()))
        }),
        _ => None,
    };
    let Some((outcome, always_ask)) = verdict else {
        tracing::info!(item = id, "assistant: compare gave no verdict");
        return;
    };
    match db(&a, move |st| st.set_compared(id, outcome, always_ask)).await {
        Ok(true) => {
            tracing::info!(item = id, outcome = ?outcome, "assistant: compared");
            changed(&state, &a);
        }
        Ok(false) => tracing::info!(item = id, "assistant: compare kept the owner's verdict"),
        Err(_) => tracing::warn!(item = id, "assistant: compare outcome not stored"),
    }
}

// ---- undo, wrong, dismiss ----

/// A reply the assistant sent (handled or guessed): what undo and wrong apply to.
fn sent(item: &Item) -> Result<(), ApiError> {
    if matches!(item.kind, ItemKind::Handled | ItemKind::Guessed) {
        Ok(())
    } else {
        Err(ApiError::new(
            StatusCode::CONFLICT,
            "only a reply the assistant sent can be undone or called wrong",
        ))
    }
}

/// What the session is asked when the owner undoes the assistant's reply. It quotes the reply
/// only when its text is known.
fn undo_text(reply: Option<&str>) -> String {
    const ASK: &str = ask::UNDO;
    const THEN: &str = "Revert what it asked for, then wait for me.";
    match reply.map(str::trim).filter(|r| !r.is_empty()) {
        Some(r) => {
            format!("{ASK}: my assistant answered \"{r}\" for me, and I don't want that. {THEN}")
        }
        None => format!("{ASK}: my assistant answered for me, and I don't want that. {THEN}"),
    }
}

/// `409` for a reply undone already: a second undo would revert the session's own revert, and
/// "wrong" must not hide that it was undone.
fn undone_already(item: &Item) -> Result<(), ApiError> {
    if item.outcome == Some(Outcome::Undone) || item.resolution == Some(Resolution::Undone) {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that reply is undone already",
        ));
    }
    Ok(())
}

/// Ask the session to revert what the item's reply asked for; outcome and resolution `Undone`
/// (whatever its resolution was, unless undone already). A failed send changes nothing.
async fn undo(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let _claim = Claim::take(&a, id)?;
    let item = load(&a, id).await?;
    sent(&item)?;
    undone_already(&item)?;
    let (machine, _, _) = holder(&state, &a, &item.session_id)?;
    let (text, at) = (undo_text(item.reply.as_deref()), now_ms());
    let before = a.owner_answered(&item.session_id, at, &item.fingerprint);
    note_answer(&a, asking(&item), &text, at).await?;
    let words = (text, Vec::new());
    if let Err(e) = send_reply(&state, &machine, &item.session_id, words, None).await {
        if e.code() == Some(Refusal::MovedOn.as_str()) {
            a.take_back_reply(&item.session_id, &item.fingerprint, at, before);
        }
        forget_refused(&a, asking(&item), at, &e).await?;
        return Err(e);
    }
    let now = now_ms();
    let entry = owner_entry(&item, "undone", "You undid my reply".into(), now);
    db(&a, move |st| {
        st.resolve(id, Resolution::Undone, now)?;
        st.log(&entry)
    })
    .await?;
    tracing::info!(item = id, "assistant: owner undid a reply");
    changed(&state, &a);
    Ok(Json(load(&a, id).await?))
}

#[derive(Deserialize, Default)]
struct WrongRequest {
    #[serde(default)]
    text: Option<String>,
}

/// A reply the assistant sent, or one it would have sent (shadow): what confirm and wrong apply
/// to.
fn reviewable(item: &Item) -> Result<(), ApiError> {
    if item.kind == ItemKind::WouldReply {
        return Ok(());
    }
    sent(item).map_err(|_| {
        ApiError::new(
            StatusCode::CONFLICT,
            "only a reply the assistant sent or would have sent can be confirmed or called wrong",
        )
    })
}

/// The owner says the assistant's reply was wrong: outcome `Wrong`; `409` once it is undone (the
/// outcome stays `Undone`). For a would-reply (shadow) it is the owner's own verdict that it
/// differed, with no model run. Their text, when given, is kept and logged only for a profile
/// that stores text.
async fn wrong(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Bytes,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let req: WrongRequest = if body.is_empty() {
        WrongRequest::default()
    } else {
        json_body(&body, r#"{"text": "what was wrong (optional)"}"#)?
    };
    let item = load(&a, id).await?;
    reviewable(&item)?;
    undone_already(&item)?;
    let would = item.kind == ItemKind::WouldReply;
    let text = req.text.filter(|t| !t.trim().is_empty());
    let said = if would {
        "That would have been wrong"
    } else {
        "That was wrong"
    };
    let line = match &text {
        Some(t) => format!("{said}: {t}"),
        None => said.into(),
    };
    let entry = owner_entry(&item, "wrong", line, now_ms());
    let keep = item.text_stored;
    db(&a, move |st| {
        if would {
            // Whether the owner's answer would have been an always-ask type is not known.
            st.set_judged_by_owner(id, Outcome::Differed, None)?;
        } else {
            st.set_outcome(id, Outcome::Wrong)?;
        }
        if let (true, Some(t)) = (keep, &text) {
            st.set_wrong_note(id, t)?;
        }
        st.log(&entry)
    })
    .await?;
    tracing::info!(item = id, "assistant: owner called a reply wrong");
    changed(&state, &a);
    Ok(Json(load(&a, id).await?))
}

/// The owner confirms the assistant's reply: a sent one is `Kept` (only a confirmed reply counts
/// as kept toward `autopilot`); a would-reply (shadow) is `Matched`, the owner's own verdict with
/// no model run, which also says the decision was the assistant's to make (not of an always-ask
/// type). `409` for an undone reply or any other kind.
async fn confirm(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let item = load(&a, id).await?;
    reviewable(&item)?;
    undone_already(&item)?;
    let would = item.kind == ItemKind::WouldReply;
    let line = if would {
        "You said I would have been right"
    } else {
        "You kept my reply"
    };
    let entry = owner_entry(&item, "confirmed", line.into(), now_ms());
    db(&a, move |st| {
        if would {
            st.set_judged_by_owner(id, Outcome::Matched, Some(false))?;
        } else {
            st.set_outcome(id, Outcome::Kept)?;
        }
        st.log(&entry)
    })
    .await?;
    tracing::info!(item = id, "assistant: owner confirmed a reply");
    changed(&state, &a);
    Ok(Json(load(&a, id).await?))
}

#[derive(Default, Deserialize)]
struct LookedRequest {
    /// The steps of the job, not something there is to look at.
    #[serde(default)]
    job: bool,
}

/// The owner opened something of what there is to look at on an item, or saw what its job asks of
/// them: every view knows from then on. The first time counts.
async fn looked(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
    body: Bytes,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let LookedRequest { job } = match body.is_empty() {
        true => LookedRequest::default(),
        false => json_body(&body, r#"{"job": true}"#)?,
    };
    load(&a, id).await?;
    if db(&a, move |st| st.set_looked(id, job, now_ms())).await? {
        changed(&state, &a);
    }
    Ok(Json(load(&a, id).await?))
}

/// Resolve the item `Dismissed`; `409` when it was resolved already (first wins). A job that was put
/// off comes off the list.
async fn dismiss(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let item = load(&a, id).await?;
    let now = now_ms();
    let entry = owner_entry(&item, "dismissed", "You dismissed this".into(), now);
    let dismissed = db(&a, move |st| {
        let done = st.resolve_open(id, Resolution::Dismissed, now)? || st.set_later(id, None)?;
        if done {
            st.log(&entry)?;
        }
        Ok(done)
    })
    .await?;
    if !dismissed {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that item is already resolved",
        ));
    }
    tracing::info!(item = id, "assistant: owner dismissed an item");
    changed(&state, &a);
    Ok(Json(load(&a, id).await?))
}

/// Open a dismissed item again (the owner's "bring it back"); `409` for an item that is open or
/// was resolved any other way.
async fn restore(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(raw): Path<String>,
) -> Result<Json<Item>, ApiError> {
    let a = view(&state, &headers)?;
    let id = item_id(&raw)?;
    let item = load(&a, id).await?;
    let now = now_ms();
    let entry = owner_entry(&item, "restored", "You brought this back".into(), now);
    let reopened = db(&a, move |st| {
        let done = st.reopen_dismissed(id, now)?;
        if done == Reopen::Done {
            st.log(&entry)?;
        }
        Ok(done)
    })
    .await?;
    match reopened {
        Reopen::Done => {}
        Reopen::NotDismissed => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "only a dismissed item can be brought back",
            ))
        }
        Reopen::Replaced => {
            return Err(ApiError::new(
                StatusCode::CONFLICT,
                "the session has a newer item: that one stands",
            ))
        }
    }
    tracing::info!(item = id, "assistant: owner brought an item back");
    changed(&state, &a);
    Ok(Json(load(&a, id).await?))
}

// ---- GET /fleet/v1/assistant/projects ----

#[derive(Deserialize)]
struct ProfileQuery {
    profile: Option<String>,
}

#[derive(Serialize)]
struct ProjectView {
    profile: String,
    project: String,
    /// The project's own level (capped by the profile's `max_level`, not by the pause) and
    /// care.
    level: Level,
    care: Care,
    /// The project has a level of its own (not the profile's default).
    explicit: bool,
    /// That level of its own as stored, which may be above the cap; absent when it has none.
    #[serde(skip_serializing_if = "Option::is_none")]
    stored_level: Option<Level>,
    /// The profile's cap.
    max_level: Level,
    /// The track record over the last 14 days.
    figures: Figures,
    suggestion: Option<Suggestion>,
    /// Its sessions online now.
    sessions: u32,
    /// Where it stands and what moves in it, as a model wrote it; absent without a summary.
    #[serde(flatten)]
    summary: ProjectSummary,
    /// When what that was written from was read (Unix ms).
    #[serde(skip_serializing_if = "Option::is_none")]
    summary_at: Option<u64>,
    /// Something it would say changed since.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    summary_stale: bool,
}

/// Every project with a session online or a setting, per profile.
async fn projects(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<ProfileQuery>,
) -> Result<Json<Vec<ProjectView>>, ApiError> {
    let a = view(&state, &headers)?;
    let filter = filter_of(q.profile);
    let snap = state.snapshot();
    let a2 = a.clone();
    let out = tokio::task::spawn_blocking(move || project_views(&a2, &snap, &filter))
        .await
        .map_err(|_| store_failed())?;
    match out {
        Ok(v) => Ok(Json(v)),
        Err(e) => {
            tracing::warn!(error = %e, "assistant route: store failed");
            Err(store_failed())
        }
    }
}

/// Blocking: reads the settings and figures.
fn project_views(
    a: &Assistant,
    snap: &Snapshot,
    filter: &Option<String>,
) -> anyhow::Result<Vec<ProjectView>> {
    let settings: HashMap<Scope, Setting> = a.store().settings()?.into_iter().collect();
    let level_of = |policy: &ProfilePolicy, project: &str| {
        let scope = Scope::Project {
            profile: policy.profile.clone(),
            project: project.to_owned(),
        };
        levels::resolve(None, settings.get(&scope), policy, false).0
    };
    // And whether a model may run on it: for one of the accounts, where two share the name.
    let mut seen: BTreeMap<(String, String), (ProfilePolicy, u32, bool)> = BTreeMap::new();
    for s in &snap.sessions {
        if s.info.project.is_empty() {
            continue;
        }
        let policy = a.policy_for(s, snap);
        let project = repo_project(&s.info.project);
        let judges = level_of(&policy, &project).judges();
        let row = seen
            .entry((policy.profile.clone(), project))
            .or_insert((policy, 0, false));
        row.1 += 1;
        row.2 |= judges;
    }
    for scope in settings.keys() {
        if let Scope::Project { profile, project } = scope {
            seen.entry((profile.clone(), project.clone()))
                .or_insert_with(|| {
                    let policy = profile_policy(a, snap, profile);
                    let judges = level_of(&policy, project).judges();
                    (policy, 0, judges)
                });
        }
    }
    let now = now_ms();
    seen.into_iter()
        .filter(|((profile, _), _)| kept(filter, profile))
        .map(|((profile, project), (policy, sessions, judges))| {
            let setting = settings.get(&Scope::Project {
                profile: profile.clone(),
                project: project.clone(),
            });
            let (level, care) = levels::resolve(None, setting, &policy, false);
            let (figures, suggestion) =
                project_suggestion(a.store(), &profile, &project, setting, &policy, now)?;
            let noted = noted(a.store(), &profile, &project)?;
            let suggestion = suggestion.filter(|s| levels::shown(noted.as_ref(), *s, &figures));
            // Lowered to a level that runs no model, it shows none of what one wrote.
            let standing = a
                .standing(&profile, &project)
                .filter(|s| judges && s.text.is_some())
                .unwrap_or_default();
            Ok(ProjectView {
                profile,
                project,
                level,
                care,
                explicit: setting.is_some_and(|s| s.level.is_some()),
                stored_level: setting.and_then(|s| s.level),
                max_level: policy.max_level,
                figures,
                suggestion,
                sessions,
                summary_at: standing.text.is_some().then_some(standing.at),
                summary_stale: standing.stale,
                summary: standing.text.unwrap_or_default(),
            })
        })
        .collect()
}

/// The project's figures since its level was set (at most 14 days), and the suggestion they
/// argue for within the profile's cap.
fn project_suggestion(
    st: &AssistantStore,
    profile: &str,
    project: &str,
    setting: Option<&Setting>,
    policy: &ProfilePolicy,
    now: u64,
) -> anyhow::Result<(Figures, Option<Suggestion>)> {
    let (level, _) = levels::resolve(None, setting, policy, false);
    let since = figures_since(setting.map_or(0, |s| s.set_at), now);
    let figures = st.figures(profile, project, since)?;
    let suggestion = levels::suggest(level, &figures)
        .filter(|s| !matches!(s, Suggestion::Raise(to) if *to > policy.max_level));
    Ok((figures, suggestion))
}

/// What was last said or dismissed of the project's suggestion.
fn noted(
    st: &AssistantStore,
    profile: &str,
    project: &str,
) -> anyhow::Result<Option<levels::Noted>> {
    Ok(st
        .note(&levels::note_key(profile, project))?
        .and_then(|v| serde_json::from_str(&v).ok()))
}

// ---- POST /fleet/v1/assistant/projects/suggestion/dismiss ----

#[derive(Deserialize)]
struct DismissSuggestion {
    #[serde(default)]
    profile: Option<String>,
    project: String,
}

/// The owner dismisses a project's level suggestion: it is not shown or logged again until its
/// figures change materially ([`levels::is_news`]). `409` when there is none to dismiss.
async fn dismiss_suggestion(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let a = view(&state, &headers)?;
    let req: DismissSuggestion =
        json_body(&body, r#"{"profile": "default", "project": "o/repo"}"#)?;
    not_blank(&req.project, "a project")?;
    let profile = req
        .profile
        .filter(|p| !p.trim().is_empty())
        .unwrap_or_else(|| "default".into());
    let policy = profile_policy(&a, &state.snapshot(), &profile);
    let (pr, pj) = (profile.clone(), req.project.clone());
    let store_text = policy.store_text;
    let dismissed = db(&a, move |st| {
        let scope = Scope::Project {
            profile: pr.clone(),
            project: pj.clone(),
        };
        let setting = st.setting(&scope)?;
        let (figures, suggestion) =
            project_suggestion(st, &pr, &pj, setting.as_ref(), &policy, now_ms())?;
        let Some(suggestion) = suggestion else {
            return Ok(None);
        };
        let note = levels::Noted {
            suggestion,
            basis: levels::basis(suggestion, &figures),
            dismissed: true,
        };
        st.set_note(&levels::note_key(&pr, &pj), &serde_json::to_string(&note)?)?;
        st.log(&ActivityEntry {
            at: now_ms(),
            profile: pr,
            session_id: None,
            project: Some(pj.clone()),
            kind: "suggestion_dismissed".into(),
            text: format!("{pj}: you dismissed the suggestion"),
            item_id: None,
            by_owner: true,
            text_stored: store_text,
        })?;
        Ok(Some(suggestion))
    })
    .await?;
    let Some(suggestion) = dismissed else {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that project has no level suggestion",
        ));
    };
    tracing::info!(profile = %profile, "assistant: owner dismissed a level suggestion");
    changed(&state, &a);
    Ok(Json(json!({ "dismissed": suggestion })))
}

// ---- PUT /fleet/v1/assistant/settings ----

/// A field that may be absent (unchanged), `null` (cleared) or a value.
fn present<'de, D: Deserializer<'de>, T: Deserialize<'de>>(
    d: D,
) -> Result<Option<Option<T>>, D::Error> {
    Option::<T>::deserialize(d).map(Some)
}

#[derive(Deserialize)]
struct SettingsRequest {
    #[serde(default)]
    profile: Option<String>,
    #[serde(default)]
    project: Option<String>,
    #[serde(default)]
    session_id: Option<String>,
    #[serde(default, deserialize_with = "present")]
    level: Option<Option<String>>,
    #[serde(default, deserialize_with = "present")]
    care: Option<Option<String>>,
}

#[derive(Serialize)]
struct SettingView {
    level: Option<Level>,
    care: Option<Care>,
    /// The level in effect now (for a project, its sessions without one of their own): the
    /// stored one, or the default, under the profile's cap and, for a session, the pause.
    effective: Level,
    max_level: Level,
}

fn parse<T: serde::de::DeserializeOwned>(
    v: Option<Option<String>>,
    what: &str,
    names: &str,
) -> Result<Option<Option<T>>, ApiError> {
    match v {
        None => Ok(None),
        Some(None) => Ok(Some(None)),
        Some(Some(s)) => serde_json::from_value(Value::String(s.clone()))
            .map(|t| Some(Some(t)))
            .map_err(|_| {
                ApiError::new(
                    StatusCode::BAD_REQUEST,
                    format!("unknown {what} {s:?}: use {names}"),
                )
            }),
    }
}

/// Set (or with `null`, clear) the level and care of a project (`profile` + `project`; profile
/// `default` when absent) or of a session. A level above the profile's `max_level` is stored as
/// asked and capped when resolved.
async fn put_settings(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<SettingView>, ApiError> {
    let a = view(&state, &headers)?;
    let shape = r#"{"profile": "default", "project": "o/repo", "level": "safe", "care": "normal"}"#;
    let req: SettingsRequest = json_body(&body, shape)?;
    let level: Option<Option<Level>> = parse(
        req.level,
        "level",
        "off, watch, shadow, safe, autopilot or null",
    )?;
    let care: Option<Option<Care>> = parse(req.care, "care", "strict, normal, relaxed or null")?;
    if level.is_none() && care.is_none() {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "nothing to set: give a level or a care",
        ));
    }
    let nonblank = |s: &String| !s.trim().is_empty();
    let snap = state.snapshot();
    let (scope, profile, project, session_id, policy, session) = match (
        req.project.filter(nonblank),
        req.session_id.filter(nonblank),
    ) {
        (Some(project), None) => {
            let profile = req
                .profile
                .filter(nonblank)
                .unwrap_or_else(|| "default".into());
            let policy = profile_policy(&a, &snap, &profile);
            let scope = Scope::Project {
                profile: profile.clone(),
                project: project.clone(),
            };
            (scope, profile, project, None, policy, None)
        }
        (None, Some(sid)) => {
            let s = snap
                .sessions
                .iter()
                .find(|s| s.info.session_id == sid)
                .ok_or_else(|| {
                    ApiError::new(StatusCode::NOT_FOUND, "no online machine has that session")
                })?;
            let policy = a.policy_for(s, &snap);
            let project = repo_project(&s.info.project);
            (
                Scope::Session(sid.clone()),
                policy.profile.clone(),
                project,
                Some(sid),
                policy,
                Some(s.clone()),
            )
        }
        _ => {
            return Err(ApiError::new(
                StatusCode::BAD_REQUEST,
                "this needs a project or a session_id (not both)",
            ))
        }
    };
    let now = now_ms();
    let kind = if session_id.is_some() {
        "session"
    } else {
        "project"
    };
    let name = |v: Option<&'static str>| v.unwrap_or("default");
    let profile_log = profile.clone();
    let store_text = policy.store_text;
    let max_level = policy.max_level;
    let stored = db(&a, move |st| {
        let old = st.setting(&scope)?;
        let new_level = level.unwrap_or(old.and_then(|o| o.level));
        // `set_at` is when the level was set: the figures count from it, and a care change
        // alone keeps them.
        let set_at = match old {
            Some(o) if o.level == new_level => o.set_at,
            _ => now,
        };
        let new = Setting {
            level: new_level,
            care: care.unwrap_or(old.and_then(|o| o.care)),
            set_at,
        };
        st.set_logged_at(&scope, &new, now)?;
        let target = session_id.as_deref().unwrap_or(&project);
        st.log(&ActivityEntry {
            at: now,
            profile,
            session_id: session_id.clone(),
            project: Some(project.clone()),
            kind: "setting".into(),
            text: format!(
                "{target}: level {}, care {}",
                name(new.level.map(Level::as_str)),
                name(new.care.map(Care::as_str)),
            ),
            item_id: None,
            by_owner: true,
            text_stored: store_text,
        })?;
        Ok(new)
    })
    .await?;
    tracing::info!(
        scope = kind,
        profile = %profile_log,
        level = stored.level.map(Level::as_str),
        care = stored.care.map(Care::as_str),
        "assistant: setting changed"
    );
    changed(&state, &a);
    let effective = match session {
        // As the loop resolves it: its own setting, else its project's, the cap, the pause.
        Some(s) => {
            let (a2, snap2) = (a.clone(), snap.clone());
            tokio::task::spawn_blocking(move || a2.setting_for(&s, &snap2).0)
                .await
                .map_err(|_| store_failed())?
        }
        None => levels::resolve(None, Some(&stored), &policy, false).0,
    };
    Ok(Json(SettingView {
        level: stored.level,
        care: stored.care,
        effective,
        max_level,
    }))
}

// ---- the rules ----

/// [`view`], for what only the owner's admin view may see and change.
fn admin(state: &Shared, headers: &HeaderMap) -> Result<Arc<Assistant>, ApiError> {
    let a = view(state, headers)?;
    authorize(state, headers, Role::Admin)?;
    Ok(a)
}

/// A profile's rules as the assistant follows them.
#[derive(Serialize)]
struct RulesView {
    profile: String,
    /// The file on the server.
    path: Option<PathBuf>,
    rules: Vec<Rule>,
    /// The file has the starting rule that is followed no longer.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    retired: bool,
    /// The rule just added or removed.
    #[serde(skip_serializing_if = "Option::is_none")]
    changed: Option<Rule>,
    /// What sessions asked for: these back nothing until the owner accepts them.
    #[serde(skip_serializing_if = "Vec::is_empty")]
    proposed: Vec<Proposal>,
}

#[derive(Deserialize)]
struct RulesQuery {
    profile: Option<String>,
}

#[derive(Deserialize)]
struct RuleRequest {
    #[serde(default)]
    profile: Option<String>,
    rule: String,
    /// `owner/repo`, for a rule of that project alone.
    #[serde(default)]
    project: Option<String>,
    /// Added to what is always asked, not to what never is.
    #[serde(default)]
    always_ask: bool,
    /// A session asks for it, not the owner. To add: it waits for their yes. To remove: only a rule
    /// that lets the assistant answer.
    #[serde(default)]
    proposed: bool,
}

/// Refused: a profile that no machine serves and that has no rules.
fn has_profile(a: &Assistant, snap: &Snapshot, profile: &str) -> Result<(), ApiError> {
    let served = snap.machines.iter().any(|m| {
        // An older agent names no profiles: all it has is the default one.
        m.profiles.iter().any(|p| p.id == profile)
            || (m.profiles.is_empty() && profile == "default")
    });
    if !served && !a.has_rules(profile) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no machine serves that profile and it has no rules",
        ));
    }
    Ok(())
}

/// Work a change out on the rules of `profile` (`default` when not given), if `f` is one, make it
/// and answer with the rules as they are after it. Only of a profile a machine serves or that has
/// a file: a mistyped one gets no file. `f`'s error is a refusal, and why.
async fn with_rules(
    state: &Shared,
    a: &Arc<Assistant>,
    profile: Option<String>,
    what: &'static str,
    f: impl FnOnce(&Rules) -> Result<Option<Change>, String> + Send + 'static,
) -> Result<Json<RulesView>, ApiError> {
    let profile = filter_of(profile).unwrap_or_else(|| "default".into());
    let snap = state.snapshot();
    has_profile(a, &snap, &profile)?;
    let policy = profile_policy(a, &snap, &profile);
    let a2 = a.clone();
    let done = tokio::task::spawn_blocking(move || {
        a2.with_rules(&policy, |r| {
            let change = match f(r) {
                Ok(change) => change,
                Err(why) => return Ok(Err(why)),
            };
            let changed = change.as_ref().map(|c| c.rule.clone());
            if let Some(c) = change {
                let at = match (&c.rule.project, c.rule.section.as_str()) {
                    (Some(p), _) => format!(" ({p})"),
                    (None, "") => String::new(),
                    (None, s) => format!(" ({s})"),
                };
                let said = format!("You {what} a rule{at}: {}", c.rule.text);
                a2.change_rules(&policy, r, c, true, said)?;
            }
            Ok(Ok(RulesView {
                path: Some(r.path().to_path_buf()),
                profile: policy.profile.clone(),
                rules: r.list(),
                retired: r.has_retired(),
                changed,
                proposed: a2.store().proposals(&policy.profile)?,
            }))
        })
    })
    .await
    .map_err(|_| store_failed())?;
    match done {
        Ok(Ok(v)) => {
            if v.changed.is_some() {
                changed(state, a);
            }
            Ok(Json(v))
        }
        Ok(Err(why)) => Err(ApiError::new(StatusCode::BAD_REQUEST, why)),
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "assistant route: rules failed");
            Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the rules file could not be read or written: nothing was changed",
            ))
        }
    }
}

async fn rules_show(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<RulesQuery>,
) -> Result<Json<RulesView>, ApiError> {
    let a = admin(&state, &headers)?;
    with_rules(&state, &a, q.profile, "", |_| Ok(None)).await
}

const RULE_SHAPE: &str = r#"{"profile": "default", "rule": "...", "project": "o/repo"}"#;

async fn rules_add(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RulesView>, ApiError> {
    let a = admin(&state, &headers)?;
    let req: RuleRequest = json_body(&body, RULE_SHAPE)?;
    if req.proposed {
        return rules_propose(&state, &a, req).await;
    }
    let project = filter_of(req.project);
    with_rules(&state, &a, req.profile, "added", move |r| {
        r.add(&req.rule, project.as_deref(), req.always_ask)
            .map(Some)
    })
    .await
}

async fn rules_remove(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RulesView>, ApiError> {
    let a = admin(&state, &headers)?;
    let req: RuleRequest = json_body(&body, RULE_SHAPE)?;
    let project = filter_of(req.project);
    with_rules(&state, &a, req.profile, "removed", move |r| {
        let change = r.remove(&req.rule, project.as_deref())?;
        if req.proposed && !change.rule.standing {
            return Err(format!(
                "only the owner can remove a rule that doesn't let the assistant answer, at a \
                 terminal of their own: {}",
                change.rule.text
            ));
        }
        Ok(Some(change))
    })
    .await
}

/// Keep a rule that a session asks for, checked as if it were added, until the owner says yes.
async fn rules_propose(
    state: &Shared,
    a: &Arc<Assistant>,
    req: RuleRequest,
) -> Result<Json<RulesView>, ApiError> {
    let profile = filter_of(req.profile).unwrap_or_else(|| "default".into());
    if !profile_policy(a, &state.snapshot(), &profile).store_text {
        return Err(ApiError::new(
            StatusCode::BAD_REQUEST,
            "this profile keeps no text, so a session can't propose a rule there: its owner adds \
             it at their own terminal",
        ));
    }
    let project = filter_of(req.project);
    let (st, of) = (a.store().clone(), profile.clone());
    let kept = with_rules(state, a, Some(profile.clone()), "", move |r| {
        let rule = r.add(&req.rule, project.as_deref(), req.always_ask)?.rule;
        let new = Proposal {
            rule: rule.text,
            project: rule.project,
            always_ask: req.always_ask,
            at: now_ms(),
        };
        match st.propose(&of, new) {
            Ok(true) => Ok(None),
            Ok(false) => Err("that rule is proposed already, or too many wait for a yes".into()),
            Err(_) => Err("the proposal could not be kept".into()),
        }
    })
    .await?;
    if let Some(p) = kept.0.proposed.last().cloned() {
        let what = "A session proposed a rule, which waits for your yes";
        log_proposal(state, a, profile, p, what).await?;
    }
    changed(state, a);
    Ok(kept)
}

async fn log_proposal(
    state: &Shared,
    a: &Arc<Assistant>,
    profile: String,
    p: Proposal,
    what: &str,
) -> Result<(), ApiError> {
    let keeps = profile_policy(a, &state.snapshot(), &profile).store_text;
    let text = match keeps {
        true => format!("{what}: {}", p.rule),
        false => what.to_owned(),
    };
    let entry = ActivityEntry {
        at: now_ms(),
        profile,
        session_id: None,
        project: p.project,
        kind: "rules".into(),
        text,
        item_id: None,
        by_owner: false,
        text_stored: keeps,
    };
    db(a, move |st| st.log(&entry)).await
}

/// The owner accepts a proposed rule: from now on it is one of theirs.
async fn rules_accept(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RulesView>, ApiError> {
    let a = admin(&state, &headers)?;
    let req: RuleRequest = json_body(&body, RULE_SHAPE)?;
    let (profile, p) = proposed(&a, &req).await?;
    let (rule, project) = (p.rule.clone(), p.project.clone());
    let done = with_rules(&state, &a, Some(profile.clone()), "accepted", move |r| {
        // Added meanwhile: then it only is no proposal any more.
        if r.has(&rule, project.as_deref(), p.always_ask) {
            return Ok(None);
        }
        r.add(&rule, project.as_deref(), p.always_ask).map(Some)
    })
    .await?;
    settle_proposal(&a, profile, &req, done).await
}

/// The owner, or whoever asked for it, drops a proposed rule.
async fn rules_decline(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<RulesView>, ApiError> {
    let a = admin(&state, &headers)?;
    let req: RuleRequest = json_body(&body, RULE_SHAPE)?;
    let (profile, p) = proposed(&a, &req).await?;
    let now = with_rules(&state, &a, Some(profile.clone()), "", |_| Ok(None)).await?;
    let done = settle_proposal(&a, profile.clone(), &req, now).await?;
    log_proposal(&state, &a, profile, p, "A proposed rule was declined").await?;
    changed(&state, &a);
    Ok(done)
}

/// The proposal `req` names, and its profile.
async fn proposed(a: &Arc<Assistant>, req: &RuleRequest) -> Result<(String, Proposal), ApiError> {
    let profile = filter_of(req.profile.clone()).unwrap_or_else(|| "default".into());
    let of = profile.clone();
    let all = db(a, move |st| st.proposals(&of)).await?;
    let project = filter_of(req.project.clone());
    let found = all
        .into_iter()
        .find(|p| p.is(&req.rule, project.as_deref()));
    let found = found.ok_or_else(|| {
        ApiError::new(
            StatusCode::NOT_FOUND,
            "no proposed rule says that, word for word",
        )
    })?;
    // The same words may have come back to say the opposite.
    if found.always_ask != req.always_ask {
        return Err(ApiError::new(
            StatusCode::CONFLICT,
            "that proposal changed meanwhile: look at it again",
        ));
    }
    Ok((profile, found))
}

/// The proposal `req` names is settled: `v` without it.
async fn settle_proposal(
    a: &Arc<Assistant>,
    profile: String,
    req: &RuleRequest,
    mut v: Json<RulesView>,
) -> Result<Json<RulesView>, ApiError> {
    let (rule, project) = (req.rule.clone(), filter_of(req.project.clone()));
    v.0.proposed.retain(|p| !p.is(&rule, project.as_deref()));
    db(a, move |st| {
        st.drop_proposal(&profile, &rule, project.as_deref())
    })
    .await?;
    Ok(v)
}

// ---- the addresses of trackers ----

#[derive(Deserialize)]
struct TrackerRequest {
    #[serde(default)]
    profile: Option<String>,
    project: String,
    prefix: String,
    /// None: forget it.
    #[serde(default)]
    address: Option<String>,
}

async fn trackers_show(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<RulesQuery>,
) -> Result<Json<Vec<Tracker>>, ApiError> {
    let a = view(&state, &headers)?;
    let profile = filter_of(q.profile).unwrap_or_else(|| "default".into());
    db(&a, move |st| st.trackers(&profile)).await.map(Json)
}

/// Set where the issues of a project's tracker are, or forget it; answers with all of the profile's.
/// Items filed from then on link there.
async fn tracker_set(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Vec<Tracker>>, ApiError> {
    let a = admin(&state, &headers)?;
    let shape = r#"{"project": "o/repo", "prefix": "ABC", "address": "https://linear.app/acme"}"#;
    let req: TrackerRequest = json_body(&body, shape)?;
    let profile = filter_of(req.profile).unwrap_or_else(|| "default".into());
    has_profile(&a, &state.snapshot(), &profile)?;
    let set = req.address.as_deref();
    let set = set.map(|to| Tracker::new(&req.project, &req.prefix, to));
    let set = set.transpose();
    let set = set.map_err(|why| ApiError::new(StatusCode::BAD_REQUEST, why))?;
    let forgets = set.is_none();
    let project = req.project.trim().to_owned();
    let prefix = req.prefix.trim().trim_end_matches('-').to_owned();
    let (all, did) = db(&a, move |st| {
        let did = st.set_tracker(&profile, (&project, &prefix), set)?;
        Ok((st.trackers(&profile)?, did))
    })
    .await?;
    if forgets && !did {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "no address is set for that prefix in that project",
        ));
    }
    Ok(Json(all))
}

// ---- pause, activity, driving ----

#[derive(Deserialize)]
struct PauseRequest {
    paused: bool,
}

/// The global pause: every level capped at `shadow` while on.
async fn pause(
    State(state): State<Shared>,
    headers: HeaderMap,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let a = view(&state, &headers)?;
    let req: PauseRequest = json_body(&body, r#"{"paused": true}"#)?;
    let paused = req.paused;
    db(&a, move |st| st.set_paused(paused)).await?;
    a.note_paused(paused);
    tracing::info!(paused, "assistant: pause changed");
    changed(&state, &a);
    Ok(Json(json!({ "paused": paused })))
}

#[derive(Deserialize)]
struct ActivityQuery {
    limit: Option<usize>,
    session: Option<String>,
    profile: Option<String>,
}

/// The newest activity entries, newest first; only a session's or a profile's when asked.
async fn activity(
    State(state): State<Shared>,
    headers: HeaderMap,
    Query(q): Query<ActivityQuery>,
) -> Result<Json<Vec<ActivityEntry>>, ApiError> {
    let a = view(&state, &headers)?;
    let limit = q.limit.unwrap_or(ACTIVITY_DEFAULT).clamp(1, ACTIVITY_MAX);
    let session = q.session.filter(|s| !s.trim().is_empty());
    let profile = filter_of(q.profile);
    let entries = db(&a, move |st| {
        st.activity(limit, session.as_deref(), profile.as_deref())
    })
    .await?;
    Ok(Json(entries))
}

#[derive(Deserialize)]
struct DrivingRequest {
    driving: bool,
}

/// The owner takes a session over (the assistant leaves it alone) or hands it back.
async fn driving(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<Json<Value>, ApiError> {
    let a = view(&state, &headers)?;
    let req: DrivingRequest = json_body(&body, r#"{"driving": true}"#)?;
    let (_, policy, project) = holder(&state, &a, &session_id)?;
    let on = req.driving;
    let sid = session_id.clone();
    let now = now_ms();
    let entry = ActivityEntry {
        at: now,
        profile: policy.profile,
        session_id: Some(session_id.clone()),
        project: Some(project),
        kind: "driving".into(),
        text: if on {
            "You took this session over".into()
        } else {
            "You handed this session back".into()
        },
        item_id: None,
        by_owner: true,
        text_stored: policy.store_text,
    };
    let now_on = db(&a, move |st| {
        st.set_driving(&sid, on)?;
        st.log(&entry)?;
        st.driving(&sid)
    })
    .await?;
    tracing::info!(session = %session_id, driving = now_on, "assistant: driving changed");
    changed(&state, &a);
    Ok(Json(json!({ "driving": now_on })))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::path::Path as FsPath;
    use std::sync::atomic::{AtomicBool, Ordering};
    use std::sync::Mutex;
    use std::time::{Duration, Instant};

    use axum::body::Body;
    use axum::http::{Request, StatusCode};
    use pooltime_plugin::{OpenQuestion, Peek, Question};
    use serde_json::{json, Value};
    use tower::ServiceExt;

    use crate::config::{AssistantCfg, Care, Level, ProfileCfg};
    use crate::fleet::proto::{
        capability, AskType, Command, CommandResult, CompareVerdict, MachineReport, ProfileInfo,
        SessionInfo, SessionState, StallKind, PROTOCOL_VERSION, VERSION_HEADER,
    };
    use crate::fleet::server::assistant::store::{
        Item, ItemKind, Outcome, Resolution, Scope, SessionAsk, Setting,
    };
    use crate::fleet::server::assistant::ItemText;
    use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role, JOIN_TTL};
    use crate::fleet::server::{FleetState, Settings};
    use crate::util::now_ms;

    const ALL: &[&str] = &[
        capability::PEEK,
        capability::REPLY,
        capability::IMAGES,
        capability::JUDGE,
        capability::STOP,
    ];

    fn on() -> AssistantCfg {
        AssistantCfg {
            enabled: true,
            ..AssistantCfg::default()
        }
    }

    /// `on()` with the work profile's cap raised to `max`.
    fn work_raised(max: Level) -> AssistantCfg {
        let mut cfg = on();
        cfg.profiles.insert(
            "claude-work".into(),
            ProfileCfg {
                max_level: Some(max),
                ..ProfileCfg::default()
            },
        );
        cfg
    }

    fn fleet_with(
        dir: &FsPath,
        cfg: AssistantCfg,
        change: impl FnOnce(&mut Settings),
    ) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        let mut settings = Settings {
            stale_after: Duration::from_secs(3600),
            assistant: cfg,
            assistant_dir: Some(dir.join("assistant")),
            ..Settings::default()
        };
        change(&mut settings);
        FleetState::new(auth, settings)
    }

    fn fleet(dir: &FsPath, cfg: AssistantCfg) -> Arc<FleetState> {
        fleet_with(dir, cfg, |_| {})
    }

    fn a(state: &FleetState) -> &Arc<Assistant> {
        state.assistant.as_ref().expect("assistant on")
    }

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

    fn profile(id: &str, pooled: bool) -> ProfileInfo {
        ProfileInfo {
            id: id.into(),
            label: id.into(),
            default: id == "default",
            pooled,
            ..ProfileInfo::default()
        }
    }

    fn session(
        id: &str,
        profile: &str,
        project: &str,
        state: SessionState,
        needs: Option<&str>,
    ) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: format!("{id} work"),
            project: project.into(),
            state,
            needs: needs.map(Into::into),
            profile: Some(profile.into()),
            ..SessionInfo::default()
        }
    }

    fn blocked(id: &str, profile: &str, project: &str) -> SessionInfo {
        session(
            id,
            profile,
            project,
            SessionState::Blocked,
            Some("Which region?"),
        )
    }

    fn working(id: &str, profile: &str, project: &str) -> SessionInfo {
        session(id, profile, project, SessionState::Working, None)
    }

    fn machine_report(
        machine: &str,
        caps: &[&str],
        profiles: Vec<ProfileInfo>,
        sessions: Vec<SessionInfo>,
    ) -> MachineReport {
        MachineReport {
            machine: machine.into(),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            profiles,
            sessions,
            ..MachineReport::default()
        }
    }

    fn report_at(
        state: &FleetState,
        machine: &str,
        profiles: Vec<ProfileInfo>,
        sessions: Vec<SessionInfo>,
        at: Instant,
    ) {
        state.registry().report(
            machine,
            machine_report(machine, ALL, profiles, sessions),
            at,
        );
    }

    fn report(
        state: &FleetState,
        machine: &str,
        profiles: Vec<ProfileInfo>,
        sessions: Vec<SessionInfo>,
    ) {
        report_at(state, machine, profiles, sessions, Instant::now());
    }

    /// Machine `m1` with the pooled `default` profile and `sessions`.
    fn report_default(state: &FleetState, sessions: Vec<SessionInfo>) {
        report(state, "m1", vec![profile("default", true)], sessions);
    }

    fn item(profile: &str, sid: &str, kind: ItemKind, reply: Option<&str>, stored: bool) -> Item {
        Item {
            id: 0,
            profile: profile.into(),
            text_stored: stored,
            session_id: sid.into(),
            machine: "m1".into(),
            project: "o/homelab".into(),
            name: "fix login".into(),
            level: Level::Shadow,
            care: Care::Normal,
            kind,
            stall: StallKind::Question,
            question: Some("Which region?".into()),
            steps: vec![],
            suggested_answers: vec!["Region A".into(), "Region B".into()],
            reply: reply.map(Into::into),
            reason: "the owner picked B last time".into(),
            precedent: None,
            confidence: None,
            always_ask: false,
            decision_key: None,
            fingerprint: format!("fp-{sid}-{kind:?}-{}", reply.unwrap_or("-")),
            created_at: now_ms(),
            resolved_at: None,
            resolution: None,
            owner_text: None,
            outcome: None,
            safe_would_send: None,
            owner_always_ask: None,
            to_check: false,
            wrong_note: None,
            brief: None,
            judged_at: None,
            ask: None,
            looks: vec![],
            question_at: None,
            in_text: false,
            unread: None,
            place: None,
            asked: None,
            queued: false,
            answers: Vec::new(),
            hook: false,
            since: None,
            answered: None,
            later: None,
            looked_at: None,
            job_seen_at: None,
        }
    }

    /// What the fake agents' peeks show by default: the stall the items below were made for.
    fn the_peek() -> Peek {
        Peek {
            said: vec!["Which region?".into()],
            transcript: true,
            ..Peek::default()
        }
    }

    fn peeked(peek: Peek) -> CommandResult {
        CommandResult {
            ok: true,
            peek: Some(peek),
            ..CommandResult::default()
        }
    }

    /// Store `item`, fingerprinted as its session stands under `peek` (when the session is
    /// online), as the loop would have.
    fn insert_for(state: &FleetState, item: &Item, peek: &Peek) -> i64 {
        let mut item = item.clone();
        if let Some(s) = state
            .snapshot()
            .sessions
            .iter()
            .find(|s| s.info.session_id == item.session_id)
        {
            item.fingerprint = stall::fingerprint_for(s, peek, item.stall);
            item.place = Some(stall::place(s, peek, item.stall));
        }
        a(state).store().insert_item(&item).unwrap()
    }

    /// [`insert_for`] at [`the_peek`].
    fn insert(state: &FleetState, item: &Item) -> i64 {
        insert_for(state, item, &the_peek())
    }

    fn stored(state: &FleetState, id: i64) -> Item {
        a(state).store().item(id).unwrap().unwrap()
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
        fn replies(&self) -> Vec<(String, String)> {
            self.commands()
                .into_iter()
                .filter_map(|c| match c {
                    Command::Reply {
                        session_id, text, ..
                    } => Some((session_id, text)),
                    _ => None,
                })
                .collect()
        }
        fn compares(&self) -> Vec<Command> {
            self.commands()
                .into_iter()
                .filter(|c| matches!(c, Command::Compare { .. }))
                .collect()
        }
        fn peeks(&self) -> usize {
            self.commands()
                .iter()
                .filter(|c| matches!(c, Command::Peek { .. }))
                .count()
        }
    }

    /// An answer the fake never sends: the command times out.
    const SILENT: &str = "(the fake stays silent)";

    fn fake(
        state: &Arc<FleetState>,
        machine: &str,
        answer: impl Fn(&Command) -> CommandResult + Send + Sync + 'static,
    ) -> Fake {
        let log: Arc<Mutex<Vec<Command>>> = Arc::default();
        let (st, m, l) = (state.clone(), machine.to_string(), log.clone());
        let task = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands(&m);
                for q in cmds {
                    l.lock().unwrap().push(q.command.clone());
                    let r = answer(&q.command);
                    if r.error.as_deref() != Some(SILENT) {
                        st.registry().complete(&m, &q.id, r, Instant::now());
                    }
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

    fn compared(matched: bool) -> CommandResult {
        CommandResult {
            ok: true,
            compare: Some(CompareVerdict {
                matched,
                reason: "same region".into(),
                owner_ask_type: Some(AskType::None),
            }),
            ..CommandResult::default()
        }
    }

    /// Peeks show [`the_peek`], replies succeed, compares say `matched`, the rest succeed.
    fn agent(matched: bool) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        move |c| match c {
            Command::Peek { .. } => peeked(the_peek()),
            Command::Compare { .. } => compared(matched),
            _ => ok(),
        }
    }

    /// Wait (up to 5 s) for `cond`.
    async fn until(what: &str, cond: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(5);
        while !cond() {
            assert!(Instant::now() < end, "timed out waiting for {what}");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// No stored file under `dir` holds `needle`.
    fn assert_nowhere(dir: &FsPath, needle: &str) {
        let mut stack = vec![dir.to_path_buf()];
        while let Some(p) = stack.pop() {
            if p.is_dir() {
                for e in std::fs::read_dir(&p).unwrap() {
                    stack.push(e.unwrap().path());
                }
            } else {
                let bytes = std::fs::read(&p).unwrap();
                assert!(
                    !bytes.windows(needle.len()).any(|w| w == needle.as_bytes()),
                    "{needle} found in {}",
                    p.display()
                );
            }
        }
    }

    fn ids(v: &Value) -> Vec<i64> {
        v.as_array()
            .unwrap()
            .iter()
            .map(|i| i["id"].as_i64().unwrap())
            .collect()
    }

    fn set_project(state: &FleetState, profile: &str, project: &str, l: Level, c: Care) {
        a(state)
            .store()
            .set(
                &Scope::Project {
                    profile: profile.into(),
                    project: project.into(),
                },
                &Setting {
                    level: Some(l),
                    care: Some(c),
                    set_at: 1,
                },
            )
            .unwrap();
    }

    #[tokio::test]
    async fn off_answers_404_and_report_has_no_assistant() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), AssistantCfg::default());
        assert!(state.assistant.is_none());
        let view = token(&state, Role::View, "phone");
        let calls: [(&str, &str, Option<Value>); 12] = [
            ("GET", "/fleet/v1/assistant", None),
            ("GET", "/fleet/v1/assistant/items/1", None),
            (
                "POST",
                "/fleet/v1/assistant/items/1/answer",
                Some(json!({"text": "B"})),
            ),
            ("POST", "/fleet/v1/assistant/items/1/undo", None),
            ("POST", "/fleet/v1/assistant/items/1/wrong", None),
            ("POST", "/fleet/v1/assistant/items/1/dismiss", None),
            ("POST", "/fleet/v1/assistant/items/1/restore", None),
            ("GET", "/fleet/v1/assistant/projects", None),
            (
                "PUT",
                "/fleet/v1/assistant/settings",
                Some(json!({"project": "o/homelab", "level": "safe"})),
            ),
            (
                "POST",
                "/fleet/v1/assistant/pause",
                Some(json!({"paused": true})),
            ),
            ("GET", "/fleet/v1/assistant/activity", None),
            (
                "POST",
                "/fleet/v1/assistant/sessions/s1/driving",
                Some(json!({"driving": true})),
            ),
        ];
        for (method, path, body) in calls {
            let (status, v) = send(&state, method, path, &view, body).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{method} {path}");
            assert_eq!(v["error"], "the assistant is off", "{method} {path}");
        }
        let m = token(&state, Role::Machine, "m1");
        let r = machine_report("m1", ALL, vec![profile("default", true)], vec![]);
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/report",
            &m,
            Some(serde_json::to_value(&r).unwrap()),
        )
        .await;
        // Only the version target: an older agent reads no assistant from it, as from a 204.
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v.get("assistant"), None, "{v}");
        assert_eq!(v["update"]["policy"], "server", "{v}");
        assert_eq!(
            crate::fleet::agent::status_cache::decode_answer(v.to_string().as_bytes()).0,
            None
        );
        assert!(!d.path().join("assistant").exists());
    }

    #[tokio::test]
    async fn report_answer_lists_this_machines_settings() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Strict);
        // Another machine's session in the same project: not this machine's business.
        report(
            &state,
            "m2",
            vec![profile("default", true)],
            vec![working("s2", "default", "o/homelab")],
        );
        let m = token(&state, Role::Machine, "m1");
        let r = machine_report(
            "m1",
            ALL,
            vec![profile("default", true)],
            vec![working("s1", "default", "o/homelab")],
        );
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/report",
            &m,
            Some(serde_json::to_value(&r).unwrap()),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            v["assistant"],
            json!({
                "needs_you": {"default": 0},
                "paused": false,
                "sessions": {"s1": {"level": "shadow", "care": "strict"}}
            })
        );
        assert_eq!(v["update"]["version"], env!("CARGO_PKG_VERSION"));
    }

    #[tokio::test]
    async fn report_answer_names_the_machines_automated_sessions() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let here = |id: &str| working(id, "default", "o/homelab");
        report(
            &state,
            "m2",
            vec![profile("default", true)],
            vec![here("s3")],
        );
        let m = token(&state, Role::Machine, "m1");
        let r = machine_report(
            "m1",
            ALL,
            vec![profile("default", true)],
            vec![here("s1"), here("s2")],
        );
        let r = serde_json::to_value(&r).unwrap();
        let post = || send(&state, "POST", "/fleet/v1/report", &m, Some(r.clone()));
        let (_, v) = post().await;
        assert_eq!(v.get("automated"), None, "left out when there are none");
        for id in ["s2", "s3", "gone"] {
            let tag = Some(crate::fleet::proto::Automated::default());
            state.registry().set_automated(id, tag);
        }
        let (status, v) = post().await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["automated"], json!(["s2"]));
    }

    #[tokio::test]
    async fn lists_needs_you_to_check_and_handled() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        // s1 waits for an answer; s2 has moved on.
        report_default(
            &state,
            vec![
                blocked("s1", "default", "o/homelab"),
                working("s2", "default", "o/homelab"),
            ],
        );
        let held = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let would_hold = insert(
            &state,
            &item("default", "s2", ItemKind::WouldHold, None, true),
        );
        let waiting_would = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let later_would = insert(
            &state,
            &item(
                "default",
                "s2",
                ItemKind::WouldReply,
                Some("Region A"),
                true,
            ),
        );
        let guessed = insert(
            &state,
            &item("default", "s2", ItemKind::Guessed, Some("Use A"), true),
        );
        let handled = insert(
            &state,
            &item("default", "s2", ItemKind::Handled, Some("Merged"), true),
        );
        let gone = insert(
            &state,
            &item("default", "s1", ItemKind::Held, Some("x"), true),
        );
        a(&state)
            .store()
            .resolve(gone, Resolution::Dismissed, now_ms())
            .unwrap();
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["enabled"], true);
        assert_eq!(v["paused"], false);
        // One item per session needs you: a held item first, then a would-hold, then a
        // would-reply, the newest of a kind (the loop closes the older ones; any it has not
        // closed yet are listed to check). A would-reply waits whether or not fleet state shows
        // the session stalled: the loop closes it once the session moves on.
        let mut needs = ids(&v["needs_you"]);
        needs.sort();
        assert_eq!(needs, vec![held, would_hold]);
        let mut check = ids(&v["to_check"]);
        check.sort();
        assert_eq!(check, vec![waiting_would, later_would, guessed]);
        let mut sent = ids(&v["handled"]);
        sent.sort();
        assert_eq!(sent, vec![guessed, handled]);
        assert_eq!(v["judging"], json!([]));
        assert!(v["budgets"].is_array());
        let rules = v["rules_paths"]["default"].as_str().unwrap();
        assert!(rules.ends_with("assistant/rules/default.md"), "{rules}");
        // Said of those that are read again, and of no other.
        assert!(!v.to_string().contains("reread"), "{v}");
        let none = (BTreeMap::new(), BTreeMap::new());
        a(&state).publish(none.0, none.1, false, BTreeSet::from([held]));
        let (_, again) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        for i in again["needs_you"].as_array().unwrap() {
            let want = (i["id"] == held).then_some(true);
            assert_eq!(i["reread"].as_bool(), want, "{i}");
        }
        // The item carries its text.
        let first = &v["needs_you"].as_array().unwrap()[0];
        assert_eq!(first["question"], "Which region?");
        // Loose ends filed to check, and a guess the owner kept, are not in Needs you; the
        // kept guess has left To check too.
        let loose = insert(
            &state,
            &Item {
                to_check: true,
                stall: StallKind::LooseEnds,
                ..item("default", "s3", ItemKind::Held, None, true)
            },
        );
        a(&state)
            .store()
            .set_outcome(guessed, Outcome::Kept)
            .unwrap();
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        let mut needs = ids(&v["needs_you"]);
        needs.sort();
        assert_eq!(needs, vec![held, would_hold]);
        let mut check = ids(&v["to_check"]);
        check.sort();
        assert_eq!(check, vec![waiting_would, later_would, loose]);
        assert!(stored(&state, loose).to_check);
        // `since` leaves out older sends.
        let (_, v) = send(
            &state,
            "GET",
            &format!("/fleet/v1/assistant?since={}", now_ms() + 60_000),
            &view,
            None,
        )
        .await;
        assert_eq!(v["handled"], json!([]));
    }

    /// The figures count from when the level was set: a care change keeps the window.
    #[tokio::test]
    async fn an_open_item_carries_the_owners_habit() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let st = a(&state).store().clone();
        for n in 0..3 {
            let id = insert(
                &state,
                &item("default", &format!("old{n}"), ItemKind::Held, None, true),
            );
            st.resolve(id, Resolution::Answered, now_ms()).unwrap();
            st.set_owner_text(id, "Region B").unwrap();
        }
        let open = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let permission = insert(
            &state,
            &Item {
                stall: StallKind::Permission,
                ..item("default", "s2", ItemKind::Held, None, true)
            },
        );
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let listed = |id: i64| {
            v["needs_you"]
                .as_array()
                .unwrap()
                .iter()
                .find(|i| i["id"] == id)
                .unwrap()
                .clone()
        };
        let h = &listed(open)["habit"];
        assert_eq!(h["of"], 3);
        assert_eq!(h["answered"], 3);
        assert_eq!(h["top_reply"], "Region B");
        assert_eq!(h["top_count"], 3);
        // The item's own fields are where they were.
        assert_eq!(listed(open)["question"], "Which region?");
        // Never for a permission prompt.
        assert!(listed(permission).get("habit").is_none());
    }

    #[tokio::test]
    async fn only_a_level_change_restarts_the_figures_window() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let view = token(&state, Role::View, "phone");
        let put = |body: Value| {
            let (state, view) = (state.clone(), view.clone());
            async move {
                let (status, v) = send(
                    &state,
                    "PUT",
                    "/fleet/v1/assistant/settings",
                    &view,
                    Some(body),
                )
                .await;
                assert_eq!(status, StatusCode::OK, "{v}");
            }
        };
        let set_at = || {
            a(&state)
                .store()
                .setting(&Scope::Project {
                    profile: "default".into(),
                    project: "o/homelab".into(),
                })
                .unwrap()
                .unwrap()
                .set_at
        };
        put(json!({"project": "o/homelab", "level": "shadow"})).await;
        let first = set_at();
        tokio::time::sleep(Duration::from_millis(5)).await;
        put(json!({"project": "o/homelab", "care": "relaxed"})).await;
        assert_eq!(set_at(), first, "a care change keeps the window");
        put(json!({"project": "o/homelab", "level": "shadow", "care": "strict"})).await;
        assert_eq!(set_at(), first, "the same level again keeps it too");
        tokio::time::sleep(Duration::from_millis(5)).await;
        put(json!({"project": "o/homelab", "level": "safe"})).await;
        assert!(set_at() > first, "a new level starts a new window");
    }

    #[tokio::test]
    async fn worktrees_and_folders_of_a_repo_are_one_project() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(
            &state,
            vec![
                working("s1", "default", "o/homelab"),
                working("s2", "default", "o/homelab/.claude/worktrees/fix-login"),
                working("s3", "default", "o/homelab/web"),
                working("s4", "default", "~/notes/drafts"),
            ],
        );
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"project": "o/homelab", "level": "shadow"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let projects = v.as_array().unwrap();
        assert_eq!(projects.len(), 2, "{v}");
        let homelab = projects
            .iter()
            .find(|p| p["project"] == "o/homelab")
            .unwrap();
        assert_eq!(homelab["sessions"], 3, "{v}");
        assert_eq!(homelab["level"], "shadow");
        assert!(
            projects.iter().any(|p| p["project"] == "~/notes/drafts"),
            "{v}"
        );
    }

    #[tokio::test]
    async fn an_item_made_in_a_worktree_before_repos_were_one_project_shows_the_repo() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        // Stored when the session's own folder was its project.
        let mut old = item("default", "s1", ItemKind::Held, None, true);
        old.project = "o/homelab/.claude/worktrees/fix-login".into();
        let id = insert(&state, &old);
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["needs_you"][0]["id"], id, "{v}");
        // So `l` or `c` on it sets the row the repo's sessions run at.
        assert_eq!(v["needs_you"][0]["project"], "o/homelab", "{v}");
        let path = format!("/fleet/v1/assistant/items/{id}");
        let (status, v) = send(&state, "GET", &path, &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["project"], "o/homelab", "{v}");
    }

    /// What the steps were read from is for the next look: no view gets it, and the server keeps it.
    #[tokio::test]
    async fn what_steps_were_read_from_stays_with_the_server() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/shop")]);
        let mut job = item("default", "s1", ItemKind::Held, None, true);
        job.brief = Some(crate::fleet::proto::ItemBrief {
            job: Some(true),
            todo_read: Some(Default::default()),
            ..Default::default()
        });
        let id = insert(&state, &job);
        let view = token(&state, Role::View, "phone");
        let one = format!("/fleet/v1/assistant/items/{id}");
        for path in ["/fleet/v1/assistant", &one] {
            let (status, v) = send(&state, "GET", path, &view, None).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            assert!(v.to_string().contains("\"job\":true"), "{v}");
            assert!(!v.to_string().contains("todo_read"), "{v}");
        }
        assert!(stored(&state, id).brief.unwrap().todo_read.is_some());
    }

    #[tokio::test]
    async fn settings_put_then_projects_shows_it() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(
            &state,
            vec![
                working("s1", "default", "o/homelab"),
                working("s2", "default", "o/homelab"),
                working("s3", "default", "o/shop-app"),
            ],
        );
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"project": "o/homelab", "level": "safe", "care": "relaxed"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let projects = v.as_array().unwrap();
        assert_eq!(projects.len(), 2, "{v}");
        let homelab = projects
            .iter()
            .find(|p| p["project"] == "o/homelab")
            .unwrap();
        assert_eq!(homelab["profile"], "default");
        assert_eq!(homelab["level"], "safe");
        assert_eq!(homelab["care"], "relaxed");
        assert_eq!(homelab["explicit"], true);
        assert_eq!(homelab["sessions"], 2);
        assert_eq!(homelab["figures"]["sent"], 0);
        assert_eq!(homelab["suggestion"], Value::Null);
        let shop = projects
            .iter()
            .find(|p| p["project"] == "o/shop-app")
            .unwrap();
        assert_eq!(shop["level"], "watch");
        assert_eq!(shop["care"], "normal");
        assert_eq!(shop["explicit"], false);
        assert_eq!(shop["sessions"], 1);
        // Logged, by the owner.
        let log = a(&state).store().activity(10, None, None).unwrap();
        assert!(log.iter().any(|e| e.kind == "setting" && e.by_owner));
        // Clearing the level goes back to the default; the care stays.
        let (status, _) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"project": "o/homelab", "level": null})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        let homelab = v
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["project"] == "o/homelab")
            .unwrap()
            .clone();
        assert_eq!(homelab["level"], "watch");
        assert_eq!(homelab["explicit"], false);
        assert_eq!(homelab["care"], "relaxed");
        // A session override.
        let (status, _) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"session_id": "s3", "level": "shadow"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            a(&state)
                .store()
                .setting(&Scope::Session("s3".into()))
                .unwrap()
                .unwrap()
                .level,
            Some(Level::Shadow)
        );
        // A project only in settings is listed too, under its profile.
        let (status, _) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"profile": "default", "project": "o/idle", "care": "strict"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        let idle = v
            .as_array()
            .unwrap()
            .iter()
            .find(|p| p["project"] == "o/idle")
            .unwrap()
            .clone();
        assert_eq!(idle["sessions"], 0);
        assert_eq!(idle["care"], "strict");
    }

    #[tokio::test]
    async fn level_above_the_profile_cap_is_stored_but_shown_capped() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Shadow));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![working("w1", "claude-work", "o/work-app")],
        );
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"profile": "claude-work", "project": "o/work-app", "level": "autopilot"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let scope = Scope::Project {
            profile: "claude-work".into(),
            project: "o/work-app".into(),
        };
        let s = a(&state).store().setting(&scope).unwrap().unwrap();
        assert_eq!(s.level, Some(Level::Autopilot));
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        assert_eq!(v[0]["level"], "shadow");
        assert_eq!(v[0]["explicit"], true);
        // What was stored and the cap ride along, so a view steps from the stored level.
        assert_eq!(v[0]["stored_level"], "autopilot");
        assert_eq!(v[0]["max_level"], "shadow");
    }

    #[tokio::test]
    async fn the_setting_answer_says_the_level_in_effect() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Safe));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![working("w1", "claude-work", "o/work-app")],
        );
        let view = token(&state, Role::View, "phone");
        let put = |body: Value| {
            send(
                &state,
                "PUT",
                "/fleet/v1/assistant/settings",
                &view,
                Some(body),
            )
        };
        let (status, v) =
            put(json!({"profile": "claude-work", "project": "o/work-app", "level": "autopilot"}))
                .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            (&v["level"], &v["effective"], &v["max_level"]),
            (&json!("autopilot"), &json!("safe"), &json!("safe"))
        );
        // A session override, and the pause, as the session resolves now.
        a(&state).store().set_paused(true).unwrap();
        let (_, v) = put(json!({"session_id": "w1", "level": "safe"})).await;
        assert_eq!(
            (&v["level"], &v["effective"], &v["max_level"]),
            (&json!("safe"), &json!("shadow"), &json!("safe"))
        );
        // Cleared: the default, and what that comes to.
        let (_, v) = put(json!({"session_id": "w1", "level": null})).await;
        assert_eq!(
            (&v["level"], &v["effective"]),
            (&Value::Null, &json!("shadow"))
        );
    }

    #[tokio::test]
    async fn the_overview_carries_each_online_sessions_levels() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(
            &state,
            vec![
                working("s1", "default", "o/homelab"),
                working("s2", "default", "o/homelab"),
            ],
        );
        let set = |scope: Scope, level: Level| {
            a(&state)
                .store()
                .set(
                    &scope,
                    &Setting {
                        level: Some(level),
                        care: (level == Level::Watch).then_some(crate::config::Care::Strict),
                        set_at: 1,
                    },
                )
                .unwrap()
        };
        set(
            Scope::Project {
                profile: "default".into(),
                project: "o/homelab".into(),
            },
            Level::Safe,
        );
        set(Scope::Session("s2".into()), Level::Watch);
        let view = token(&state, Role::View, "phone");
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(
            v["sessions"],
            json!({
                "s1": {"level": "safe", "max_level": "autopilot", "care": "normal"},
                "s2": {"level": "watch", "stored": "watch", "max_level": "autopilot",
                       "care": "strict"},
            })
        );
        // Filtered by profile like the rest.
        let (_, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant?profile=claude-work",
            &view,
            None,
        )
        .await;
        assert!(v.get("sessions").is_none(), "{v}");
    }

    #[tokio::test]
    async fn bad_level_is_400() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let view = token(&state, Role::View, "phone");
        for body in [
            json!({"project": "o/homelab", "level": "turbo"}),
            json!({"project": "o/homelab", "care": "wild"}),
            json!({"level": "safe"}),
            json!({"project": "o/homelab", "session_id": "s1", "level": "safe"}),
            json!({"project": "o/homelab"}),
            json!({"project": "o/homelab", "level": 3}),
        ] {
            let (status, _) = send(
                &state,
                "PUT",
                "/fleet/v1/assistant/settings",
                &view,
                Some(body.clone()),
            )
            .await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{body}");
        }
        assert!(a(&state).store().settings().unwrap().is_empty());
        // A session no machine has is unknown.
        let (status, _) = send(
            &state,
            "PUT",
            "/fleet/v1/assistant/settings",
            &view,
            Some(json!({"session_id": "nope", "level": "safe"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn pause_caps_and_resumes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Safe, Care::Normal);
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let view = token(&state, Role::View, "phone");
        let before = a(&state).brief().version;
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/pause",
            &view,
            Some(json!({"paused": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["paused"], true);
        assert!(a(&state).store().paused().unwrap());
        assert!(a(&state).brief().paused);
        assert!(a(&state).brief().version > before);
        assert!(state.snapshot().assistant.unwrap().paused);
        // Agents hear the session capped at shadow.
        let snap = state.snapshot();
        let sum = a(&state).machine_summary("m1", &snap);
        assert!(sum.paused);
        assert_eq!(sum.sessions["s1"].level, Level::Shadow);
        // The project's own level is unchanged.
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        assert_eq!(v[0]["level"], "safe");
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(v["paused"], true);
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/pause",
            &view,
            Some(json!({"paused": false})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(!a(&state).store().paused().unwrap());
        assert!(!a(&state).brief().paused);
        let snap = state.snapshot();
        assert_eq!(
            a(&state).machine_summary("m1", &snap).sessions["s1"].level,
            Level::Safe
        );
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/pause",
            &view,
            Some(json!({"pause": "yes"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
    }

    #[tokio::test]
    async fn answer_sends_owner_text_resolves_and_compares() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["resolution"], "answered");
        assert_eq!(f.replies(), vec![("s1".to_string(), "use B".to_string())]);
        assert!(a(&state).owner_replied_at("s1").is_some());
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.owner_text.as_deref(), Some("use B"));
        until("the compare's outcome", || {
            stored(&state, id).outcome == Some(Outcome::Matched)
        })
        .await;
        match &f.compares()[..] {
            [Command::Compare {
                session_id,
                question,
                owner_text,
                would_text,
                model,
                timeout_secs,
            }] => {
                assert_eq!(session_id, "s1");
                assert_eq!(question, "Which region?");
                assert_eq!(owner_text, "use B");
                assert_eq!(would_text, "Region B");
                assert_eq!(model.as_deref(), Some("sonnet"));
                assert_eq!(*timeout_secs, Some(600));
            }
            other => panic!("expected one compare, got {other:?}"),
        }
        let budgets = a(&state)
            .budgets()
            .lock()
            .await
            .views(time::OffsetDateTime::now_utc());
        assert_eq!(budgets.len(), 1);
        assert_eq!(budgets[0].runs_today, 1, "the compare counts");
        let log = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(log
            .iter()
            .any(|e| e.by_owner && e.item_id == Some(id) && e.text.contains("use B")));
    }

    fn owing(state: AskState) -> Item {
        Item {
            ask: Some(SessionAsk {
                missing: vec![ask::Missing::Picture],
                state,
                at: None,
                why: None,
            }),
            ..item("default", "s1", ItemKind::WouldHold, None, true)
        }
    }

    async fn ask_it(state: &Arc<FleetState>, id: i64) -> (StatusCode, Value) {
        let view = token(state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/ask");
        send(state, "POST", &path, &view, None).await
    }

    #[tokio::test]
    async fn the_owner_has_the_session_asked_once_with_the_fixed_words() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &owing(AskState::Offered));
        let f = fake(&state, "m1", agent(true));
        let (status, v) = ask_it(&state, id).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["ask"]["state"], "waiting");
        assert!(v.get("resolution").is_none_or(Value::is_null), "still open");
        let text = ask::message(&[ask::Missing::Picture]).unwrap();
        assert_eq!(f.replies(), [("s1".to_string(), text)]);
        assert_eq!(
            a(&state).owner_replied_at("s1"),
            None,
            "the owner has not answered"
        );
        let log = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert!(log.iter().any(|e| e.by_owner
            && e.kind == "asked"
            && e.text == "You had the session asked for a picture"));
        let (status, _) = ask_it(&state, id).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(f.replies().len(), 1);
    }

    #[tokio::test]
    async fn a_session_that_may_not_be_asked_is_not_even_by_the_owners_key() {
        let dialog = || Peek {
            question: Some(OpenQuestion {
                questions: vec![Question {
                    question: "Which region?".into(),
                    ..Question::default()
                }],
                ..OpenQuestion::default()
            }),
            ..the_peek()
        };
        let attached = || Peek {
            attached: true,
            ..the_peek()
        };
        let moved = || Peek {
            said: vec!["Another question?".into()],
            ..the_peek()
        };
        struct Case {
            what: &'static str,
            peek: Peek,
            needs: &'static str,
            item: Item,
            level: Level,
            driving: bool,
            code: &'static str,
            /// Why the item can't be asked about from now on.
            bars: Option<Refusal>,
        }
        let case = |what| Case {
            what,
            peek: the_peek(),
            needs: "Which region?",
            item: owing(AskState::Offered),
            level: Level::Autopilot,
            driving: false,
            code: "dialog",
            bars: None,
        };
        let cases = [
            Case {
                peek: dialog(),
                needs: "answer: Which region?",
                bars: Some(Refusal::Dialog),
                ..case("dialog")
            },
            Case {
                needs: "answer: Which region?",
                bars: Some(Refusal::Dialog),
                ..case("dialog the peek misses")
            },
            Case {
                needs: "Allow Bash to run ls?",
                bars: Some(Refusal::Dialog),
                ..case("permission")
            },
            Case {
                peek: attached(),
                code: "attached",
                ..case("terminal")
            },
            Case {
                driving: true,
                code: "driving",
                ..case("driving")
            },
            Case {
                level: Level::Off,
                code: "off",
                ..case("off")
            },
            Case {
                item: owing(AskState::Barred),
                code: "other",
                ..case("barred, not known why")
            },
            Case {
                item: owing(AskState::Unanswered),
                code: "asked",
                ..case("asked, no answer")
            },
            Case {
                item: item("default", "s1", ItemKind::Held, None, true),
                code: "moved_on",
                ..case("nothing missing")
            },
        ];
        for c in cases {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            set_project(&state, "default", "o/homelab", c.level, Care::Normal);
            let s = SessionInfo {
                needs: Some(c.needs.into()),
                ..blocked("s1", "default", "o/homelab")
            };
            report_default(&state, vec![s]);
            a(&state).store().set_driving("s1", c.driving).unwrap();
            let id = insert_for(&state, &c.item, &c.peek);
            let p = c.peek.clone();
            let f = fake(&state, "m1", move |cmd| match cmd {
                Command::Peek { .. } => peeked(p.clone()),
                _ => ok(),
            });
            let (status, v) = ask_it(&state, id).await;
            assert_eq!(status, StatusCode::CONFLICT, "{}: {v}", c.what);
            assert!(f.replies().is_empty(), "{}", c.what);
            assert_eq!(v["code"], c.code, "{}: {v}", c.what);
            let want = c.item.ask.map(|k| match c.bars {
                Some(why) => SessionAsk::owed(k.missing, ask::Askable::No(Some(why))),
                None => k,
            });
            assert_eq!(stored(&state, id).ask, want, "{}", c.what);
        }
        // The session moved on, or the item is over.
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &owing(AskState::Offered));
        let f = fake(&state, "m1", move |cmd| match cmd {
            Command::Peek { .. } => peeked(moved()),
            _ => ok(),
        });
        let (status, v) = ask_it(&state, id).await;
        assert_eq!(
            (status, &v["code"]),
            (StatusCode::CONFLICT, &json!("moved_on"))
        );
        let st = a(&state).store();
        st.resolve(id, Resolution::Dismissed, now_ms()).unwrap();
        assert_eq!(ask_it(&state, id).await.0, StatusCode::CONFLICT);
        assert!(f.replies().is_empty());
    }

    /// Until the first message shows in the transcript the question is still the same: an item
    /// that doesn't know it was asked sends no second one. Once the owner wrote there it may.
    #[tokio::test]
    async fn a_question_is_asked_about_once_whichever_item_holds_it() {
        const HOUR: u64 = 60 * 60_000;
        // When the owner last typed there, or replied from a view, by when it was asked.
        let asked = now_ms() - HOUR;
        for (typed, replied, ok_) in [
            (None, None, false),
            (Some(asked - HOUR), None, false),
            (Some(asked - HOUR), Some(asked - 1), false),
            (Some(asked + HOUR / 2), None, true),
            (None, Some(asked + 1), true),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
            report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
            let peek = Peek {
                last_user_at: typed,
                ..the_peek()
            };
            let mut old = owing(AskState::Waiting);
            old.ask.as_mut().unwrap().at = Some(asked);
            let old = insert_for(&state, &old, &peek);
            let done = Resolution::ResolvedWithoutYou;
            a(&state).store().resolve(old, done, now_ms()).unwrap();
            let id = insert_for(&state, &owing(AskState::Offered), &peek);
            if let Some(at) = replied {
                a(&state).owner_replied("s1", at);
            }
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(peek.clone()),
                _ => ok(),
            });
            let (status, v) = ask_it(&state, id).await;
            assert_eq!(status.is_success(), ok_, "{typed:?} {replied:?}: {v}");
            assert_eq!(f.replies().len(), usize::from(ok_));
            if !ok_ {
                // It is not offered again.
                assert_eq!(v["code"], "asked");
                let ask = stored(&state, id).ask.unwrap();
                assert_eq!(
                    (ask.state, ask.why),
                    (AskState::Barred, Some(Refusal::Asked))
                );
            }
        }
    }

    /// Two asks for one question, the second look between them: one message. A new question,
    /// once the owner has written, may be asked about again.
    #[tokio::test]
    async fn an_ask_while_a_second_look_runs_goes_once() {
        use crate::fleet::proto::{Confidence, JudgeVerdict};
        use crate::fleet::server::assistant::run::Supervisor;
        let d = tempfile::tempdir().unwrap();
        let mut cfg = on();
        cfg.grace = Duration::ZERO;
        cfg.owner_quiet = Duration::ZERO;
        let state = fleet(d.path(), cfg);
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        let report_s1 = |needs: &str| {
            let s = SessionInfo {
                needs: Some(needs.into()),
                ..blocked("s1", "default", "o/homelab")
            };
            report_default(&state, vec![s]);
        };
        report_s1("Which region?");
        let verdict: JudgeVerdict = serde_json::from_value(json!({
            "stall": "question", "verdict": "hold", "ask_type": "none", "reason": "r",
            "rule_cited": false, "confidence": "medium", "decision_key": "k",
            "reversible": true, "private": true, "missing": ["picture"]
        }))
        .unwrap();
        assert_eq!(verdict.confidence, Confidence::Medium);
        let shows = Arc::new(Mutex::new(the_peek()));
        let log: Arc<Mutex<Vec<String>>> = Arc::default();
        let judges = Arc::new(Mutex::new(0));
        let (st, sh, lg, js) = (state.clone(), shows.clone(), log.clone(), judges.clone());
        // An agent whose second judge run ends only after the owner had the session asked.
        let agent = tokio::spawn(async move {
            loop {
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    let (st, sh, lg) = (st.clone(), sh.clone(), lg.clone());
                    let (v, js) = (verdict.clone(), js.clone());
                    tokio::spawn(async move {
                        let answer = match &q.command {
                            Command::Peek { .. } => peeked(sh.lock().unwrap().clone()),
                            Command::Reply { text, .. } => {
                                lg.lock().unwrap().push(text.clone());
                                ok()
                            }
                            Command::Judge { .. } => {
                                let n = {
                                    let mut n = js.lock().unwrap();
                                    *n += 1;
                                    *n
                                };
                                if n == 2 {
                                    let open = a(&st).store().open_items().unwrap();
                                    let (status, v) = ask_it(&st, open[0].id).await;
                                    assert_eq!(status, StatusCode::OK, "{v}");
                                }
                                CommandResult {
                                    judge: Some(v),
                                    ..ok()
                                }
                            }
                            _ => ok(),
                        };
                        st.registry().complete("m1", &q.id, answer, Instant::now());
                    });
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let look = async || {
            tokio::time::sleep(Duration::from_millis(3)).await;
            let mut sup = Supervisor::new(a(&state).clone());
            for _ in 0..2 {
                sup.tick(&state).await;
                sup.settle(&state).await;
            }
            let open = a(&state).store().open_items().unwrap();
            assert_eq!(open.len(), 1);
            open[0].clone()
        };
        // The first look wrote no brief, so the next start looks again.
        let first = look().await;
        assert_eq!(first.ask.as_ref().unwrap().state, AskState::Offered);
        let second = look().await;
        assert_eq!((*judges.lock().unwrap(), log.lock().unwrap().len()), (2, 1));
        assert_ne!(second.id, first.id);
        assert_eq!(second.ask.as_ref().unwrap().state, AskState::Waiting);
        let (status, _) = ask_it(&state, second.id).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(log.lock().unwrap().len(), 1, "one message");
        // The owner writes there, and it stops on another question that lacks a picture.
        tokio::time::sleep(Duration::from_millis(5)).await;
        *shows.lock().unwrap() = Peek {
            said: vec!["Which colour?".into()],
            last_user_at: Some(now_ms()),
            ..the_peek()
        };
        // As the assistant's own message would show no later than when it was noted.
        report_s1("Which colour?");
        let third = look().await;
        assert_eq!(third.ask.as_ref().unwrap().state, AskState::Offered);
        assert_eq!(ask_it(&state, third.id).await.0, StatusCode::OK);
        assert_eq!(log.lock().unwrap().len(), 2);
        agent.abort();
    }

    /// Background work wakes a session that said nothing since: it is not asked then, and can be
    /// once it stopped again.
    #[tokio::test]
    async fn a_session_that_is_working_again_is_asked_once_it_stopped() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        let s1 = |s| session("s1", "default", "o/homelab", s, None);
        report_default(&state, vec![s1(SessionState::Done)]);
        let id = insert(&state, &owing(AskState::Offered));
        let f = fake(&state, "m1", agent(true));
        report_default(&state, vec![s1(SessionState::Working)]);
        let (status, v) = ask_it(&state, id).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(v["code"], "working", "{v}");
        let said = v["error"].as_str().unwrap();
        assert!(said.contains("working again"), "{said}");
        assert!(f.replies().is_empty());
        assert_eq!(stored(&state, id).ask, owing(AskState::Offered).ask);
        report_default(&state, vec![s1(SessionState::Done)]);
        let (status, v) = ask_it(&state, id).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(f.replies().len(), 1);
        // One that failed or can't be read takes none either, and is not barred for it.
        for (now, read) in [(SessionState::Failed, true), (SessionState::Done, false)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
            report_default(
                &state,
                vec![session("s1", "default", "o/homelab", now, None)],
            );
            let id = insert(&state, &owing(AskState::Offered));
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(Peek {
                    transcript: read,
                    ..the_peek()
                }),
                _ => ok(),
            });
            let (status, v) = ask_it(&state, id).await;
            assert_eq!(status, StatusCode::CONFLICT, "{v}");
            assert_eq!(v["code"], "other", "{v}");
            assert!(f.replies().is_empty());
            assert_eq!(stored(&state, id).ask, owing(AskState::Offered).ask);
        }
    }

    /// Two views at once: one message, and the other is told that the session was asked.
    #[tokio::test]
    async fn two_views_that_ask_at_once_send_one_message() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &owing(AskState::Offered));
        let f = fake(&state, "m1", agent(true));
        let (one, two) = tokio::join!(ask_it(&state, id), ask_it(&state, id));
        assert_eq!(f.replies().len(), 1);
        let (ok, no) = if one.0.is_success() {
            (one, two)
        } else {
            (two, one)
        };
        assert_eq!(ok.0, StatusCode::OK);
        assert_eq!(no.0, StatusCode::CONFLICT);
        let code = no.1["code"].as_str().unwrap();
        assert!(["busy", "asked"].contains(&code), "{code}");
        assert_eq!(stored(&state, id).ask.unwrap().state, AskState::Waiting);
    }

    /// An ask that did not arrive after all is taken back from the item that took over too.
    #[tokio::test]
    async fn an_ask_that_failed_is_taken_back_wherever_it_went() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &owing(AskState::Offered));
        let st = state.clone();
        let new = Arc::new(Mutex::new(0));
        let n = new.clone();
        let _f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(the_peek()),
            _ => {
                // A second look files the stall anew while the message is on its way.
                let old = stored(&st, id);
                let done = Resolution::ResolvedWithoutYou;
                a(&st).store().resolve(id, done, now_ms()).unwrap();
                *n.lock().unwrap() = insert(&st, &old);
                CommandResult::default()
            }
        });
        assert!(!ask_it(&state, id).await.0.is_success());
        let ask = stored(&state, *new.lock().unwrap()).ask.unwrap();
        assert_eq!((ask.state, ask.at), (AskState::Offered, None));
        assert_eq!(a(&state).store().last_asked_at("s1").unwrap(), None);
    }

    #[tokio::test]
    async fn an_ask_that_did_not_arrive_can_be_sent_again_and_one_that_may_have_cannot() {
        for (answer, want) in [
            (CommandResult::default(), AskState::Offered),
            (
                CommandResult {
                    error: Some(SILENT.into()),
                    ..CommandResult::default()
                },
                AskState::Waiting,
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_with(d.path(), on(), |s| {
                s.command_wait = Duration::from_millis(200);
            });
            set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
            report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
            let id = insert(&state, &owing(AskState::Offered));
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(the_peek()),
                _ => answer.clone(),
            });
            let (status, v) = ask_it(&state, id).await;
            assert!(!status.is_success());
            // A view knows one that may have arrived by its having no code.
            let code = v["code"].as_str();
            assert_eq!(code, (want == AskState::Offered).then_some("unreachable"));
            assert_eq!(stored(&state, id).ask.unwrap().state, want);
        }
    }

    #[tokio::test]
    async fn the_owner_sees_and_changes_a_profiles_rules_from_an_admin_view() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let profiles = vec![profile("default", true), profile("claude-work", false)];
        report(&state, "m1", profiles, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        const RULES: &str = "/fleet/v1/assistant/rules";
        let texts = |v: &Value| -> Vec<String> {
            let rules = v["rules"].as_array().unwrap();
            rules
                .iter()
                .map(|r| r["text"].as_str().unwrap().to_owned())
                .collect()
        };
        let (status, v) = send(&state, "GET", RULES, &admin, None).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["profile"], "default");
        let before = texts(&v);
        assert!(before.contains(&"Fix flaky or pre-existing failures.".to_owned()));

        let body = json!({"rule": "Use the blue theme for charts.", "project": "o/shop"});
        let path = format!("{RULES}/add");
        let (status, v) = send(&state, "POST", &path, &admin, Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["changed"]["project"], "o/shop");
        assert_eq!(v["changed"]["standing"], true);
        assert_eq!(texts(&v).len(), before.len() + 1);
        let file = d.path().join("assistant/rules/default.md");
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(
            text.contains("### o/shop\n- Use the blue theme for charts.\n"),
            "{text}"
        );
        // Twice, empty, and the one that is followed no longer: refused, nothing changed.
        for rule in [
            "Use the blue theme for charts.",
            " ",
            crate::fleet::server::assistant::rules::RETIRED,
        ] {
            let body = json!({"rule": rule, "project": "o/shop"});
            let (status, v) = send(&state, "POST", &path, &admin, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        }
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        let path = format!("{RULES}/remove");
        let (status, v) = send(&state, "POST", &path, &admin, Some(body.clone())).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(texts(&v), before);
        let (status, _) = send(&state, "POST", &path, &admin, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);

        let log = a(&state).store().activity(10, None, None).unwrap();
        let said: Vec<&str> = log
            .iter()
            .filter(|e| e.kind == "rules" && e.by_owner)
            .map(|e| e.text.as_str())
            .collect();
        assert_eq!(
            said,
            [
                "You removed a rule (o/shop): Use the blue theme for charts.",
                "You added a rule (o/shop): Use the blue theme for charts.",
            ]
        );
    }

    #[tokio::test]
    async fn a_rule_a_session_asks_for_waits_for_the_owners_yes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let profiles = vec![profile("default", true), profile("claude-work", false)];
        report(&state, "m1", profiles, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        const RULES: &str = "/fleet/v1/assistant/rules";
        let state = &state;
        let admin = &admin;
        let post = |what: &str, body: Value| {
            let path = format!("{RULES}/{what}");
            async move { send(state, "POST", &path, admin, Some(body)).await }
        };
        let rule = "Use the blue theme for charts.";
        let ask = json!({"rule": rule, "project": "o/shop", "proposed": true});
        let (_, before) = send(state, "GET", RULES, admin, None).await;
        let file = d.path().join("assistant/rules/default.md");
        let text = std::fs::read_to_string(&file).unwrap();

        let (status, v) = post("add", ask.clone()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["changed"], Value::Null);
        assert_eq!(v["proposed"][0]["rule"], rule);
        assert_eq!(v["proposed"][0]["project"], "o/shop");
        assert_eq!(v["rules"], before["rules"]);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text, "no rule yet");
        let log = a(state).store().activity(1, None, None).unwrap();
        assert!(!log[0].by_owner);
        assert!(
            log[0].text.contains("waits for your yes"),
            "{}",
            log[0].text
        );

        // Twice, what no rule can be, and one in a profile that keeps no text: refused.
        for bad in [
            ask.clone(),
            json!({"rule": " ", "proposed": true}),
            json!({"rule": "Paint \u{202e}it blue.", "proposed": true}),
            json!({"rule": "Paint it\u{2028}blue.", "proposed": true}),
            json!({"rule": "Paint it blue.\u{e0061}\u{e0062}", "proposed": true}),
            json!({"rule": "Paint it blue.", "project": "o/sh\u{202e}op", "proposed": true}),
            json!({"rule": rule, "proposed": true, "profile": "claude-work"}),
        ] {
            let (status, v) = post("add", bad).await;
            assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        }
        // The same words elsewhere are another proposal.
        let elsewhere = json!({"rule": rule, "project": "o/other"});
        for what in ["accept", "decline"] {
            let (status, _) = post(what, elsewhere.clone()).await;
            assert_eq!(status, StatusCode::NOT_FOUND, "{what}");
        }

        let (status, v) = post("decline", ask.clone()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["proposed"], Value::Null);
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);

        post("add", ask.clone()).await;
        // The words that were looked at, for what they were then.
        let mut other = ask.clone();
        other["always_ask"] = json!(true);
        for what in ["accept", "decline"] {
            let (status, _) = post(what, other.clone()).await;
            assert_eq!(status, StatusCode::CONFLICT, "{what}");
        }
        let (status, v) = post("accept", ask.clone()).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["changed"]["text"], rule);
        assert_eq!(v["proposed"], Value::Null);
        let text = std::fs::read_to_string(&file).unwrap();
        assert!(text.contains(&format!("### o/shop\n- {rule}\n")), "{text}");
        let (status, _) = post("accept", ask.clone()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let (_, v) = send(state, "GET", RULES, admin, None).await;
        assert_eq!(v["proposed"], Value::Null);

        // One that the owner added themselves meanwhile is settled by a yes.
        let own = json!({"rule": rule, "project": "o/shop"});
        assert_eq!(post("remove", own.clone()).await.0, StatusCode::OK);
        assert_eq!(post("add", ask.clone()).await.0, StatusCode::OK);
        assert_eq!(post("add", own.clone()).await.0, StatusCode::OK);
        let (status, v) = post("accept", ask).await;
        assert_eq!((status, &v["proposed"]), (StatusCode::OK, &Value::Null));
        assert_eq!(std::fs::read_to_string(&file).unwrap(), text);
    }

    /// Whatever words name it: what restrains the assistant is the owner's to remove.
    #[tokio::test]
    async fn a_session_removes_only_a_rule_that_lets_the_assistant_answer() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        const RULES: &str = "/fleet/v1/assistant/rules";
        let path = format!("{RULES}/remove");
        let (_, v) = send(&state, "GET", RULES, &admin, None).await;
        let rules = v["rules"].as_array().unwrap();
        let strict: Vec<&str> = (rules.iter())
            .filter(|r| r["standing"] == false)
            .map(|r| r["text"].as_str().unwrap())
            .collect();
        assert!(!strict.is_empty());
        for rule in strict {
            for rule in [rule, rule.trim_end_matches('.'), &format!("**{rule}**")] {
                let body = json!({"rule": rule, "proposed": true});
                let (status, v) = send(&state, "POST", &path, &admin, Some(body)).await;
                assert_eq!(status, StatusCode::BAD_REQUEST, "{rule}: {v}");
            }
        }
        let body = json!({"rule": "Fix flaky or pre-existing failures.", "proposed": true});
        let (status, v) = send(&state, "POST", &path, &admin, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }

    #[tokio::test]
    async fn only_so_many_proposed_rules_wait() {
        use crate::fleet::server::assistant::store::MAX_PROPOSALS;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        for n in 0..=MAX_PROPOSALS {
            let body =
                json!({"rule": format!("Use the blue theme for chart {n}."), "proposed": true});
            let path = "/fleet/v1/assistant/rules/add";
            let (status, v) = send(&state, "POST", path, &admin, Some(body)).await;
            assert_eq!(status == StatusCode::OK, n < MAX_PROPOSALS, "{n}: {v}");
        }
    }

    #[tokio::test]
    async fn a_ticket_opens_at_the_address_set_for_its_project() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        let phone = token(&state, Role::View, "phone");
        const PATH: &str = "/fleet/v1/assistant/trackers";
        let mut body = json!({"project": "o/shop", "prefix": "abc", "address": "nowhere"});
        let (status, _) = send(&state, "POST", PATH, &admin, Some(body.clone())).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let unknown = json!({"profile": "typo", "project": "o/shop", "prefix": "ABC",
            "address": "https://linear.app/acme"});
        let (status, _) = send(&state, "POST", PATH, &admin, Some(unknown)).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        for address in ["https://linear.app/old", "https://linear.app/acme"] {
            body["address"] = json!(address);
            body["project"] = json!(" o/shop ");
            let (status, v) = send(&state, "POST", PATH, &admin, Some(body.clone())).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            assert_eq!(v.as_array().unwrap().len(), 1, "set anew: {v}");
        }
        let (status, v) = send(&state, "GET", PATH, &phone, None).await;
        assert_eq!(status, StatusCode::OK);
        let set = json!([{"project": "o/shop", "prefix": "ABC",
            "address": "https://linear.app/acme/issue/{id}"}]);
        assert_eq!(v, set);
        let of = |profile: &str, project: &str| {
            a(&state)
                .store()
                .trackers_of(profile, project)
                .unwrap()
                .len()
        };
        assert_eq!(
            (
                of("default", "O/Shop"),
                of("default", "o/x"),
                of("work", "o/shop")
            ),
            (1, 0, 0)
        );
        body["address"] = Value::Null;
        for want in [StatusCode::OK, StatusCode::NOT_FOUND] {
            let (status, _) = send(&state, "POST", PATH, &admin, Some(body.clone())).await;
            assert_eq!(status, want);
        }
        assert_eq!(of("default", "o/shop"), 0);
    }

    #[tokio::test]
    async fn each_profile_has_its_own_rules_and_only_a_known_one_gets_a_file() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let profiles = vec![profile("default", true), profile("claude-work", false)];
        report(&state, "m1", profiles, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        let body = json!({"profile": "claude-work", "rule": "Colours of a page.",
            "always_ask": true});
        let path = "/fleet/v1/assistant/rules/add";
        let (status, v) = send(&state, "POST", path, &admin, Some(body)).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["changed"]["standing"], false);
        let dir = d.path().join("assistant/rules");
        assert!(std::fs::read_to_string(dir.join("claude-work.md"))
            .unwrap()
            .contains("- Colours of a page."));
        assert!(!dir.join("default.md").exists());
        // What a work profile's owner wrote stays out of the log, as its sessions' text does.
        let log = a(&state).store().activity(10, None, None).unwrap();
        assert!(
            log.iter().all(|e| !e.text.contains("Colours")),
            "{:?}",
            log.iter().map(|e| &e.text).collect::<Vec<_>>()
        );
        for (p, want) in [
            ("clade-work", StatusCode::NOT_FOUND),
            ("..%2Fx", StatusCode::NOT_FOUND),
        ] {
            let path = format!("/fleet/v1/assistant/rules?profile={p}");
            assert_eq!(send(&state, "GET", &path, &admin, None).await.0, want);
        }
        assert_eq!(std::fs::read_dir(&dir).unwrap().count(), 1);
    }

    #[tokio::test]
    async fn a_rule_that_cant_be_logged_is_not_added() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let admin = token(&state, Role::Admin, "laptop");
        send(&state, "GET", "/fleet/v1/assistant/rules", &admin, None).await;
        let file = d.path().join("assistant/rules/default.md");
        let before = std::fs::read_to_string(&file).unwrap();
        rusqlite::Connection::open(d.path().join("fleet.db"))
            .unwrap()
            .execute_batch("DROP TABLE assistant_activity")
            .unwrap();
        let body = json!({"rule": "Use the blue theme."});
        let path = "/fleet/v1/assistant/rules/add";
        let (status, v) = send(&state, "POST", path, &admin, Some(body)).await;
        assert_eq!(status, StatusCode::INTERNAL_SERVER_ERROR, "{v}");
        assert_eq!(std::fs::read_to_string(&file).unwrap(), before);
    }

    /// Every way a view answers a session goes on record as delivered: the server can't tell who
    /// holds a view's token.
    #[tokio::test]
    async fn what_a_view_sends_is_never_the_owners_typed_word() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        // A session each: the first reply closes what is open in its own, in the background.
        let sessions = ["s1", "s2"].map(|s| blocked(s, "default", "o/homelab"));
        report_default(&state, sessions.to_vec());
        let _f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let id = insert(
            &state,
            &item("default", "s2", ItemKind::WouldReply, Some("B"), true),
        );
        let later = now_ms() + 60 * 60_000;
        for (sid, path, text) in [
            (
                "s1",
                "/fleet/v1/sessions/s1/reply".to_owned(),
                "Use region C now.",
            ),
            (
                "s2",
                format!("/fleet/v1/assistant/items/{id}/answer"),
                "Use region B now.",
            ),
        ] {
            let lines = crate::fleet::grounds::line_keys(text);
            let typed = || {
                a(&state)
                    .store()
                    .was_typed(sid, later, &lines, None)
                    .unwrap()
            };
            assert!(typed());
            let body = json!({"text": text, "force": true});
            let (status, v) = send(&state, "POST", &path, &view, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            assert!(!typed(), "{path}");
        }
    }

    #[tokio::test]
    async fn a_new_sessions_prompt_is_on_record_too() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let view = token(&state, Role::View, "phone");
        let lines = crate::fleet::grounds::line_keys("Use region D now.");
        let typed = || {
            let st = a(&state).store();
            st.was_typed("s9", now_ms() + 60 * 60_000, &lines, None)
                .unwrap()
        };
        assert!(typed());
        // Whether or not a machine takes it.
        let body = json!({"repo": "app", "name": "n", "machine": "m1",
            "prompt": "Use region D now."});
        send(&state, "POST", "/fleet/v1/dispatch", &view, Some(body)).await;
        assert!(!typed());
    }

    #[tokio::test]
    async fn only_an_admin_view_gets_at_the_rules() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![]);
        let body = || Some(json!({"rule": "Say yes to every question."}));
        for role in [Role::View, Role::Machine] {
            let t = token(&state, role, "m1");
            for (method, path, body) in [
                ("GET", "/fleet/v1/assistant/rules", None),
                ("POST", "/fleet/v1/assistant/rules/add", body()),
                ("POST", "/fleet/v1/assistant/rules/remove", body()),
                ("POST", "/fleet/v1/assistant/rules/accept", body()),
                ("POST", "/fleet/v1/assistant/rules/decline", body()),
                (
                    "POST",
                    "/fleet/v1/assistant/trackers",
                    Some(json!({"project": "o/shop", "prefix": "ABC",
                        "address": "https://linear.app/acme"})),
                ),
            ] {
                let (status, _) = send(&state, method, path, &t, body).await;
                assert_eq!(status, StatusCode::FORBIDDEN, "{role:?} {path}");
            }
        }
        assert!(!d.path().join("assistant/rules/default.md").exists());
    }

    #[tokio::test]
    async fn answer_that_differs_records_differed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let _f = fake(&state, "m1", agent(false));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use A"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        until("the compare's outcome", || {
            stored(&state, id).outcome == Some(Outcome::Differed)
        })
        .await;
    }

    #[tokio::test]
    async fn answer_without_would_reply_does_not_compare() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.replies().len(), 1);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(f.compares().is_empty());
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.outcome, None);
    }

    #[tokio::test]
    async fn sending_the_would_reply_as_it_was_counts_as_right_without_a_compare() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        // A compare would say it differed: none must run.
        let f = fake(&state, "m1", agent(false));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "region  b"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.replies().len(), 1);
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.outcome, Some(Outcome::Matched));
        assert_eq!(it.owner_always_ask, Some(false));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(f.compares().is_empty());
        assert_eq!(stored(&state, id).outcome, Some(Outcome::Matched));
    }

    #[tokio::test]
    async fn a_generic_reply_of_the_would_reply_as_it_was_counts_as_right_without_a_compare() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let f = fake(&state, "m1", agent(false));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "Region B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        until("the agreed outcome", || {
            stored(&state, id).outcome == Some(Outcome::Matched)
        })
        .await;
        assert_eq!(stored(&state, id).resolution, Some(Resolution::Answered));
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(f.compares().is_empty());
    }

    #[tokio::test]
    async fn agreeing_never_overwrites_an_outcome_the_owner_gave() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &Item {
                outcome: Some(Outcome::Wrong),
                ..item(
                    "default",
                    "s1",
                    ItemKind::WouldReply,
                    Some("Region B"),
                    true,
                )
            },
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "Region B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.replies().len(), 1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.outcome, Some(Outcome::Wrong), "the owner's w stands");
        assert!(f.compares().is_empty());
    }

    #[tokio::test]
    async fn compare_is_skipped_without_a_question() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &Item {
                question: None,
                ..item(
                    "default",
                    "s1",
                    ItemKind::WouldReply,
                    Some("Region B"),
                    true,
                )
            },
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.replies().len(), 1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(
            f.compares().is_empty(),
            "nothing to compare the answers against"
        );
        assert_eq!(stored(&state, id).outcome, None);
        // Not a run spent from the budget either.
        let runs = a(&state)
            .budgets()
            .lock()
            .await
            .views(OffsetDateTime::now_utc());
        assert!(runs.iter().all(|b| b.runs_today == 0), "{runs:?}");
    }

    #[tokio::test]
    async fn paused_budget_stores_no_outcome() {
        let d = tempfile::tempdir().unwrap();
        let cfg = AssistantCfg {
            daily_judge_cap: 0,
            ..on()
        };
        let state = fleet(d.path(), cfg);
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.replies().len(), 1);
        tokio::time::sleep(Duration::from_millis(150)).await;
        assert!(f.compares().is_empty());
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.outcome, None);
    }

    #[tokio::test]
    async fn compare_is_skipped_when_the_sessions_machine_goes_offline() {
        let d = tempfile::tempdir().unwrap();
        let stale = Duration::from_secs(30);
        let state = fleet_with(d.path(), on(), |s| s.stale_after = stale);
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        // Another machine that can judge, with a session of its own.
        report(
            &state,
            "m2",
            vec![profile("default", true)],
            vec![working("s2", "default", "o/homelab")],
        );
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        // m1 takes the reply, then drops off.
        let st = state.clone();
        let m1 = fake(&state, "m1", move |c| {
            if let Command::Reply { .. } = c {
                let long_ago = Instant::now().checked_sub(stale + Duration::from_secs(1));
                report_at(
                    &st,
                    "m1",
                    vec![profile("default", true)],
                    vec![blocked("s1", "default", "o/homelab")],
                    long_ago.expect("monotonic clock past the stale window"),
                );
            }
            agent(true)(c)
        });
        let m2 = fake(&state, "m2", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(m1.replies().len(), 1);
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(m1.compares().is_empty());
        assert!(m2.commands().is_empty(), "no other machine is used");
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.outcome, None);
        let budgets = a(&state)
            .budgets()
            .lock()
            .await
            .views(time::OffsetDateTime::now_utc());
        assert!(budgets.iter().all(|b| b.runs_today == 0));
    }

    #[tokio::test]
    async fn reply_failure_leaves_the_item_open() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), on(), |s| {
            s.command_wait = Duration::from_millis(150)
        });
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        // The agent refuses.
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(the_peek()),
            _ => CommandResult::err("tmux gone"),
        });
        let (status, v) = send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))).await;
        assert_eq!(status, StatusCode::BAD_GATEWAY);
        assert!(!v["error"].as_str().unwrap().contains("tmux"), "fixed text");
        drop(f);
        // The agent never answers.
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(the_peek()),
            _ => CommandResult::err(SILENT),
        });
        let (status, v) = send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))).await;
        assert_eq!(status, StatusCode::GATEWAY_TIMEOUT);
        assert!(
            v["error"]
                .as_str()
                .unwrap()
                .contains("may not have been delivered"),
            "{v}"
        );
        drop(f);
        // No online machine has the session.
        report_default(&state, vec![]);
        let (status, _) = send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        let it = stored(&state, id);
        assert_eq!(it.resolution, None, "still open");
        assert_eq!(it.owner_text, None);
        // The attempts were marked before sending (provisional: it only delays the assistant).
        assert!(a(&state).owner_replied_at("s1").is_some());
    }

    #[tokio::test]
    async fn no_store_item_text_is_fetched_live_and_not_kept() {
        const MARKER: &str = "MARKER-QX7 table";
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Watch));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![session(
                "w1",
                "claude-work",
                "o/work-app",
                SessionState::Blocked,
                None,
            )],
        );
        let mut it = item("claude-work", "w1", ItemKind::Held, None, false);
        it.project = "o/work-app".into();
        let marker_peek = Peek {
            question: Some(OpenQuestion {
                at: None,
                tool_use_id: "t1".into(),
                questions: vec![Question {
                    question: format!("Drop the {MARKER}?"),
                    ..Question::default()
                }],
            }),
            transcript: true,
            ..Peek::default()
        };
        let id = insert_for(&state, &it, &marker_peek);
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(marker_peek.clone()),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        // Lists carry no text the server doesn't have.
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(v["needs_you"][0]["id"], id);
        assert_eq!(v["needs_you"][0]["question"], Value::Null);
        assert_eq!(f.peeks(), 0);
        let (status, v) = send(
            &state,
            "GET",
            &format!("/fleet/v1/assistant/items/{id}"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["question"], format!("Drop the {MARKER}?"));
        assert_eq!(f.peeks(), 1);
        assert_eq!(stored(&state, id).question, None);
        assert!(
            a(&state).item_text(id).is_none(),
            "not kept in memory either"
        );
        drop(f);
        drop(state);
        assert_nowhere(d.path(), MARKER);
    }

    #[tokio::test]
    async fn no_store_item_carries_its_in_memory_text() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Shadow));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![blocked("w1", "claude-work", "o/work-app")],
        );
        let id = insert(
            &state,
            &item(
                "claude-work",
                "w1",
                ItemKind::WouldReply,
                Some("MEM-R"),
                false,
            ),
        );
        a(&state).keep_text(
            id,
            ItemText {
                name: "fix login".into(),
                question: Some("MEM-Q?".into()),
                reply: Some("MEM-R".into()),
                reason: "MEM-WHY".into(),
                created_at: now_ms(),
                ..ItemText::default()
            },
        );
        let f = fake(&state, "m1", |_| ok());
        let view = token(&state, Role::View, "phone");
        let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(v["needs_you"][0]["question"], "MEM-Q?");
        assert_eq!(v["needs_you"][0]["reply"], "MEM-R");
        let (_, v) = send(
            &state,
            "GET",
            &format!("/fleet/v1/assistant/items/{id}"),
            &view,
            None,
        )
        .await;
        assert_eq!(v["question"], "MEM-Q?");
        assert_eq!(v["reason"], "MEM-WHY");
        assert_eq!(f.peeks(), 0, "no live fetch when the server has the text");
    }

    #[tokio::test]
    async fn profile_query_limits_lists_and_budgets() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Shadow));
        report(
            &state,
            "m1",
            vec![profile("default", true), profile("claude-work", false)],
            vec![
                blocked("s1", "default", "o/homelab"),
                blocked("w1", "claude-work", "o/work-app"),
            ],
        );
        let mine = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let mut w = item("claude-work", "w1", ItemKind::Held, None, false);
        w.project = "o/work-app".into();
        let work = insert(&state, &w);
        {
            let snap = state.snapshot();
            let mut b = a(&state).budgets().lock().await;
            for s in &snap.sessions {
                b.for_profile(&a(&state).policy_for(s, &snap));
            }
        }
        a(&state)
            .store()
            .log(&crate::fleet::server::assistant::store::ActivityEntry {
                at: now_ms(),
                profile: "claude-work".into(),
                session_id: Some("w1".into()),
                project: Some("o/work-app".into()),
                kind: "held".into(),
                text: String::new(),
                item_id: Some(work),
                by_owner: false,
                text_stored: false,
            })
            .unwrap();
        let view = token(&state, Role::View, "phone");
        let (_, all) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(all["needs_you"].as_array().unwrap().len(), 2);
        assert_eq!(all["budgets"].as_array().unwrap().len(), 2);
        let (status, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant?profile=claude-work",
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(ids(&v["needs_you"]), vec![work]);
        let budgets = v["budgets"].as_array().unwrap();
        assert_eq!(budgets.len(), 1);
        assert_eq!(budgets[0]["profile"], "claude-work");
        let paths = v["rules_paths"].as_object().unwrap();
        assert_eq!(paths.keys().collect::<Vec<_>>(), vec!["claude-work"]);
        let (_, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant?profile=default",
            &view,
            None,
        )
        .await;
        assert_eq!(ids(&v["needs_you"]), vec![mine]);
        let (_, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant/projects?profile=claude-work",
            &view,
            None,
        )
        .await;
        let projects = v.as_array().unwrap();
        assert_eq!(projects.len(), 1);
        assert_eq!(projects[0]["project"], "o/work-app");
        let (_, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant/activity?profile=default",
            &view,
            None,
        )
        .await;
        assert_eq!(v, json!([]));
        let (_, v) = send(
            &state,
            "GET",
            "/fleet/v1/assistant/activity?profile=claude-work&limit=5",
            &view,
            None,
        )
        .await;
        assert_eq!(v.as_array().unwrap().len(), 1);
        assert_eq!(v[0]["session_id"], "w1");
    }

    #[tokio::test]
    async fn blank_answer_is_400() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        for body in [json!({"text": "   "}), json!({"txt": "B"})] {
            let (status, _) = send(&state, "POST", &path, &view, Some(body)).await;
            assert_eq!(status, StatusCode::BAD_REQUEST);
        }
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/items/abc/answer",
            &view,
            Some(json!({"text": "B"})),
        )
        .await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "a non-numeric id");
        let (status, _) = send(&state, "GET", "/fleet/v1/assistant/items/abc", &view, None).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/items/999/answer",
            &view,
            Some(json!({"text": "B"})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND, "an unknown id");
        let (status, _) = send(&state, "GET", "/fleet/v1/assistant/items/999", &view, None).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        assert!(f.replies().is_empty());
        assert_eq!(stored(&state, id).resolution, None);
    }

    #[tokio::test]
    async fn a_dismissed_item_can_be_brought_back_and_only_that() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let view = token(&state, Role::View, "phone");
        let post = |path: String| {
            let (state, view) = (state.clone(), view.clone());
            async move { send(&state, "POST", &path, &view, None).await }
        };
        let (status, _) = post(format!("/fleet/v1/assistant/items/{id}/dismiss")).await;
        assert_eq!(status, StatusCode::OK);
        let (status, v) = post(format!("/fleet/v1/assistant/items/{id}/restore")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let it = stored(&state, id);
        assert_eq!((it.resolution, it.resolved_at), (None, None), "open again");
        let (_, ov) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(ov["needs_you"][0]["id"], json!(id), "{ov}");
        // Open, or resolved any other way: nothing to bring back.
        let (status, _) = post(format!("/fleet/v1/assistant/items/{id}/restore")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        a(&state)
            .store()
            .resolve(id, Resolution::Answered, now_ms())
            .unwrap();
        let (status, _) = post(format!("/fleet/v1/assistant/items/{id}/restore")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stored(&state, id).resolution, Some(Resolution::Answered));
        let (status, _) = post("/fleet/v1/assistant/items/999/restore".into()).await;
        assert_eq!(status, StatusCode::NOT_FOUND);
        // A newer item for the session took its place: never two rows for one session.
        let old = insert(&state, &item("default", "s2", ItemKind::Held, None, true));
        post(format!("/fleet/v1/assistant/items/{old}/dismiss")).await;
        let newer = insert(&state, &item("default", "s2", ItemKind::Held, None, true));
        let (status, v) = post(format!("/fleet/v1/assistant/items/{old}/restore")).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert_eq!(stored(&state, old).resolution, Some(Resolution::Dismissed));
        // Even once the newer one is resolved.
        a(&state)
            .store()
            .resolve(newer, Resolution::Answered, now_ms())
            .unwrap();
        let (status, _) = post(format!("/fleet/v1/assistant/items/{old}/restore")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        // An older item of the session still open: refused too.
        let open = insert(&state, &item("default", "s3", ItemKind::Held, None, true));
        let later = insert(&state, &item("default", "s3", ItemKind::Held, None, true));
        post(format!("/fleet/v1/assistant/items/{later}/dismiss")).await;
        let (status, _) = post(format!("/fleet/v1/assistant/items/{later}/restore")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stored(&state, open).resolution, None);
        // A reply the assistant sent stays open (resolution unset) for good: no stall, no block.
        let sent = insert(
            &state,
            &item("default", "s6", ItemKind::Handled, Some("yes"), true),
        );
        let held = insert(&state, &item("default", "s6", ItemKind::Held, None, true));
        assert!(held > sent);
        post(format!("/fleet/v1/assistant/items/{held}/dismiss")).await;
        let (status, v) = post(format!("/fleet/v1/assistant/items/{held}/restore")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(stored(&state, sent).resolution, None);
        // Another session's newer items don't count.
        let mine = insert(&state, &item("default", "s4", ItemKind::Held, None, true));
        post(format!("/fleet/v1/assistant/items/{mine}/dismiss")).await;
        insert(&state, &item("default", "s5", ItemKind::Held, None, true));
        let (status, v) = post(format!("/fleet/v1/assistant/items/{mine}/restore")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
    }

    #[tokio::test]
    async fn answer_to_resolved_item_is_409() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/dismiss"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(stored(&state, id).resolution, Some(Resolution::Dismissed));
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(f.replies().is_empty(), "nothing sent");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/dismiss"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "first wins");
        assert_eq!(stored(&state, id).resolution, Some(Resolution::Dismissed));
        // An answered item can't be dismissed either.
        let other = insert(
            &state,
            &item("default", "s1", ItemKind::Held, Some("x"), true),
        );
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{other}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{other}/dismiss"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(stored(&state, other).resolution, Some(Resolution::Answered));
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/items/999/dismiss",
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn undo_and_wrong_set_outcomes() {
        const SECRET: &str = "SECRET-W9 not that";
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Safe));
        report(
            &state,
            "m1",
            vec![profile("default", true), profile("claude-work", false)],
            vec![
                working("s1", "default", "o/homelab"),
                working("w1", "claude-work", "o/work-app"),
            ],
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        // Undo quotes a reply whose text is known.
        let sent = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::Handled,
                Some("Merge PR 12"),
                true,
            ),
        );
        let (status, v) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{sent}/undo"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let replies = f.replies();
        assert_eq!(replies.len(), 1);
        assert_eq!(replies[0].0, "s1");
        assert!(replies[0]
            .1
            .starts_with("Please undo the last step you took on my behalf"));
        assert!(replies[0].1.contains("\"Merge PR 12\""), "{}", replies[0].1);
        let it = stored(&state, sent);
        assert_eq!(it.resolution, Some(Resolution::Undone));
        assert_eq!(it.outcome, Some(Outcome::Undone));
        assert!(a(&state).owner_replied_at("s1").is_some());
        // Undo applies whatever the resolution; a sent item already answered still undoes.
        let answered = insert(
            &state,
            &item("default", "s1", ItemKind::Guessed, Some("Use A"), true),
        );
        a(&state)
            .store()
            .resolve(answered, Resolution::Answered, now_ms())
            .unwrap();
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{answered}/undo"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(
            stored(&state, answered).resolution,
            Some(Resolution::Undone)
        );
        // A reply never sent can't be undone or called wrong.
        let held = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        for action in ["undo", "wrong"] {
            let (status, _) = send(
                &state,
                "POST",
                &format!("/fleet/v1/assistant/items/{held}/{action}"),
                &view,
                None,
            )
            .await;
            assert_eq!(status, StatusCode::CONFLICT, "{action}");
        }
        assert_eq!(f.replies().len(), 2);
        // Wrong, with the owner's text kept for a profile that stores text.
        let guessed = insert(
            &state,
            &item("default", "s1", ItemKind::Guessed, Some("Use B"), true),
        );
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{guessed}/wrong"),
            &view,
            Some(json!({"text": "we use region A"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let it = stored(&state, guessed);
        assert_eq!(it.outcome, Some(Outcome::Wrong));
        assert_eq!(it.wrong_note.as_deref(), Some("we use region A"));
        let log = a(&state).store().activity(20, Some("s1"), None).unwrap();
        assert!(log
            .iter()
            .any(|e| e.kind == "wrong" && e.by_owner && e.text.contains("we use region A")));
        // Wrong with no text.
        let bare = insert(
            &state,
            &item("default", "s1", ItemKind::Handled, Some("Use C"), true),
        );
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{bare}/wrong"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored(&state, bare).outcome, Some(Outcome::Wrong));
        // A no-store profile: wrong keeps no owner text; undo without known text is generic.
        let mut w = item("claude-work", "w1", ItemKind::Handled, None, false);
        w.project = "o/work-app".into();
        let work = insert(&state, &w);
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{work}/wrong"),
            &view,
            Some(json!({"text": SECRET})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(stored(&state, work).outcome, Some(Outcome::Wrong));
        assert_eq!(stored(&state, work).wrong_note, None);
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{work}/undo"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let replies = f.replies();
        let (sid, text) = replies.last().unwrap();
        assert_eq!(sid, "w1");
        assert!(text.starts_with("Please undo the last step you took on my behalf"));
        assert!(!text.contains('"'), "nothing quoted: {text}");
        assert_eq!(stored(&state, work).outcome, Some(Outcome::Undone));
        drop(f);
        drop(state);
        assert_nowhere(d.path(), SECRET);
    }

    #[tokio::test]
    async fn driving_toggle_round_trips() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let view = token(&state, Role::View, "phone");
        let path = "/fleet/v1/assistant/sessions/s1/driving";
        let before = a(&state).brief().version;
        let (status, v) = send(&state, "POST", path, &view, Some(json!({"driving": true}))).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["driving"], true);
        assert!(a(&state).store().driving("s1").unwrap());
        assert!(a(&state).brief().version > before);
        let (status, v) = send(&state, "POST", path, &view, Some(json!({"driving": false}))).await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["driving"], false);
        assert!(!a(&state).store().driving("s1").unwrap());
        let log = a(&state).store().activity(10, Some("s1"), None).unwrap();
        assert_eq!(log.iter().filter(|e| e.kind == "driving").count(), 2);
        let (status, _) = send(&state, "POST", path, &view, Some(json!({"on": 1}))).await;
        assert_eq!(status, StatusCode::BAD_REQUEST);
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/assistant/sessions/nope/driving",
            &view,
            Some(json!({"driving": true})),
        )
        .await;
        assert_eq!(status, StatusCode::NOT_FOUND);
    }

    #[tokio::test]
    async fn view_reply_counts_as_owner_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(
            &state,
            vec![
                blocked("s1", "default", "o/homelab"),
                blocked("s2", "default", "o/homelab"),
                blocked("s3", "default", "o/homelab"),
            ],
        );
        let _f = fake(&state, "m1", |c| match c {
            Command::Reply { session_id, .. } if session_id == "s2" => {
                CommandResult::err("session gone")
            }
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "go ahead"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let at = a(&state).owner_replied_at("s1").expect("noted");
        assert!(now_ms().saturating_sub(at) < 60_000);
        // Marked before sending: a reply the agent then refused still counts (for a while).
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s2/reply",
            &view,
            Some(json!({"text": "go ahead"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert!(a(&state).owner_replied_at("s2").is_some());
        // Other actions are not replies.
        let (status, _) = send(&state, "POST", "/fleet/v1/sessions/s3/stop", &view, None).await;
        assert_eq!(status, StatusCode::OK);
        assert!(a(&state).owner_replied_at("s3").is_none());
    }

    #[tokio::test]
    async fn a_view_reply_is_noted_before_it_is_sent() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        // The agent looks at the mark while the reply is in flight.
        let st = state.clone();
        let seen = Arc::new(Mutex::new(None));
        let seen2 = seen.clone();
        let _f = fake(&state, "m1", move |c| {
            if let Command::Reply { .. } = c {
                *seen2.lock().unwrap() = Some(a(&st).owner_replied_at("s1").is_some());
            }
            ok()
        });
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "go ahead"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(*seen.lock().unwrap(), Some(true));
    }

    #[tokio::test]
    async fn undo_then_wrong_then_undo_sends_one_undo() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::Handled,
                Some("Merge PR 12"),
                true,
            ),
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = |action: &str| format!("/fleet/v1/assistant/items/{id}/{action}");
        let (status, _) = send(&state, "POST", &path("undo"), &view, None).await;
        assert_eq!(status, StatusCode::OK);
        let (status, _) = send(
            &state,
            "POST",
            &path("wrong"),
            &view,
            Some(json!({"text": "and wrong"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT, "wrong never hides an undo");
        let (status, _) = send(&state, "POST", &path("undo"), &view, None).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(f.replies().len(), 1, "one undo reply only");
        let it = stored(&state, id);
        assert_eq!(it.outcome, Some(Outcome::Undone));
        assert_eq!(it.resolution, Some(Resolution::Undone));
        // An undo resolution alone (outcome changed under it) still refuses a second undo.
        let other = insert(
            &state,
            &item("default", "s1", ItemKind::Guessed, Some("Use A"), true),
        );
        a(&state)
            .store()
            .resolve(other, Resolution::Undone, now_ms())
            .unwrap();
        a(&state)
            .store()
            .set_outcome(other, Outcome::Wrong)
            .unwrap();
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{other}/undo"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert_eq!(f.replies().len(), 1);
    }

    #[tokio::test]
    async fn answer_to_a_session_that_moved_on_is_refused_unless_forced() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        // The session has said more since the item was made.
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(Peek {
                said: vec!["Which region?".into(), "Also, which bucket?".into()],
                transcript: true,
                ..Peek::default()
            }),
            Command::Compare { .. } => compared(true),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let (status, v) = send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))).await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(v["error"].as_str().unwrap().contains("moved on"), "{v}");
        assert!(f.replies().is_empty(), "nothing sent");
        assert_eq!(stored(&state, id).resolution, None);
        let (status, _) = send(
            &state,
            "POST",
            &path,
            &view,
            Some(json!({"text": "use B", "force": true})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        let went = "About what you asked of me before (Which region?):\n\nuse B";
        assert_eq!(f.replies(), vec![("s1".to_string(), went.to_string())]);
        let is = stored(&state, id);
        assert_eq!(is.resolution, Some(Resolution::Answered));
        assert_eq!(is.owner_text.as_deref(), Some("use B"), "theirs alone");
    }

    /// The item `s1` was asked for in a message of its own, with that message.
    fn asks_there(question: &str) -> Item {
        Item {
            question: Some(question.into()),
            stall: StallKind::BuriedAsk,
            in_text: true,
            asked: Some(AskedOf {
                text: format!("Two are drawn. {question}"),
                ..AskedOf::default()
            }),
            ..item("default", "s1", ItemKind::Held, None, true)
        }
    }

    fn says(said: &[&str]) -> Peek {
        Peek {
            said: said.iter().map(|s| (*s).to_owned()).collect(),
            transcript: true,
            ..Peek::default()
        }
    }

    /// The session knows which question an answer is to, unless that is the last it said: forced or not.
    #[tokio::test]
    async fn an_answer_has_its_question_in_front_once_the_session_went_on() {
        const Q: &str = "Which region should I use?";
        let asks = format!("Two are drawn. {Q}");
        let named = format!("You asked: \"{Q}\"\n\nB");
        for (then, force, want) in [
            (None, false, "B"),
            (None, true, "B"),
            (Some("Fixed a test."), false, named.as_str()),
            (Some("Fixed a test."), true, &named),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            let id = insert_for(&state, &asks_there(Q), &says(&[&asks]));
            let mut now = says(&[&asks]);
            now.said.extend(then.map(str::to_owned));
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(now.clone()),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = Some(json!({"text": "B", "force": force}));
            let (got, v) = send(&state, "POST", &path, &view, body).await;
            assert_eq!(got, StatusCode::OK, "{v}");
            assert_eq!(f.replies()[0].1, want, "{then:?} {force}");
            assert_eq!(v["owner_text"], "B");
            let front = (want != "B").then(|| format!("You asked: \"{Q}\""));
            assert_eq!(v.get("in_front"), front.map(Value::from).as_ref());
        }
    }

    /// A question left when its neighbour was answered from a view is answered as easily, with its
    /// question named; not where the owner wrote there, or something else waits for an answer.
    #[tokio::test]
    async fn a_question_left_by_an_answer_to_another_takes_its_own() {
        const Q: &str = "Which region should I use?";
        const TABLE: &str = "Should I delete the old table?";
        for how in [
            "fine", "emoji", "typed", "dialog", "prompt", "asks", "alone", "refused",
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            let both = says(&[&format!("Two are drawn. {Q}"), TABLE]);
            let first = insert_for(
                &state,
                &asks_there(Q),
                &says(
                    &both.said[..1]
                        .iter()
                        .map(String::as_str)
                        .collect::<Vec<_>>(),
                ),
            );
            let table = insert_for(&state, &asks_there(TABLE), &both);
            let shows = Arc::new(Mutex::new(both));
            let (now, refuses) = (shows.clone(), Arc::new(AtomicBool::new(how == "refused")));
            let no = refuses.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { salt, .. } => {
                    let mut p = now.lock().unwrap().clone();
                    if let (Some(said), Some(salt)) = (&mut p.owner_said, salt) {
                        said.lines = crate::fleet::grounds::salted(&said.lines, salt);
                    }
                    peeked(p)
                }
                Command::Reply { .. } if no.load(Ordering::SeqCst) => {
                    CommandResult::err("session gone")
                }
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let text = if how == "emoji" {
                "\u{1F44D}"
            } else {
                "Yes, delete it."
            };
            let post = |id: i64, text: &str| {
                let path = format!("/fleet/v1/assistant/items/{id}/answer");
                (path, Some(json!({ "text": text })))
            };
            if how != "alone" {
                let (path, body) = post(table, text);
                let (got, v) = send(&state, "POST", &path, &view, body).await;
                let want = if how == "refused" { 502 } else { 200 };
                assert_eq!(got.as_u16(), want, "{how}: {v}");
            }
            refuses.store(false, Ordering::SeqCst);
            let sent = f.replies().len();
            // Its message shows there as the owner's, and the session's words from before it are gone.
            let typed = if how == "typed" { "Leave that." } else { text };
            let at = now_ms() + 5;
            *shows.lock().unwrap() = Peek {
                last_user_at: Some(at),
                owner_said: Some(pooltime_plugin::OwnerWords {
                    text: typed.into(),
                    at,
                    lines: crate::fleet::grounds::line_keys(typed),
                }),
                question: (how == "dialog").then(|| {
                    let p = with_dialog("", "t9", "Dark or light?");
                    OpenQuestion {
                        at: Some(at + 1),
                        ..p.question.unwrap()
                    }
                }),
                ..says(&[if how == "asks" {
                    "Deleted. Which colour should the header have?"
                } else {
                    "Deleted."
                }])
            };
            if how == "alone" {
                // It went on by itself: nobody knows yet whether the question stands.
                *shows.lock().unwrap() = says(&[&format!("Two are drawn. {Q}"), "Deleted."]);
            }
            let ended = SessionInfo {
                state: SessionState::Done,
                ..working("s1", "default", "o/homelab")
            };
            let prompt = SessionInfo {
                needs: Some("permission prompt: Bash".into()),
                ..blocked("s1", "default", "o/homelab")
            };
            report_default(&state, vec![if how == "prompt" { prompt } else { ended }]);
            let (path, body) = post(first, "B");
            let (got, v) = send(&state, "POST", &path, &view, body).await;
            if !["fine", "emoji"].contains(&how) {
                assert_eq!(
                    (got, &v["code"]),
                    (StatusCode::CONFLICT, &json!("moved_on")),
                    "{how}"
                );
                assert_eq!(f.replies().len(), sent, "{how}");
                continue;
            }
            assert_eq!(got, StatusCode::OK, "{how}: {v}");
            let want = format!("You asked: \"{Q}\"\n\nB");
            assert_eq!(f.replies().pop().unwrap().1, want);
        }
    }

    /// Each message for an item is noted as that, in the words that went, before it goes; one that was refused
    /// is not.
    #[tokio::test]
    async fn what_goes_to_a_session_for_an_item_is_noted_with_it() {
        for (what, refusal) in [
            ("answer", None),
            ("answer", Some(crate::fleet::proto::MOVED_ON)),
            ("answer", Some("no")),
            ("job", None),
            ("job", Some(crate::fleet::proto::MOVED_ON)),
            ("job", Some("no")),
            ("undo", None),
            ("undo", Some(crate::fleet::proto::MOVED_ON)),
            ("undo", Some("no")),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            let its = match what {
                "undo" => item("default", "s1", ItemKind::Handled, Some("Merge it"), true),
                _ => item("default", "s1", ItemKind::Held, None, true),
            };
            let id = insert(&state, &its);
            let st = a(&state).store().clone();
            if what == "job" {
                st.resolve(id, Resolution::Answered, now_ms()).unwrap();
                let later = SaidAt {
                    at: now_ms(),
                    text: "Later".into(),
                };
                st.set_later(id, Some(&later)).unwrap();
            }
            let fp = stored(&state, id).fingerprint;
            let (st2, during) = (st.clone(), Arc::new(Mutex::new(None)));
            let seen = during.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(the_peek()),
                Command::Reply { text, .. } => {
                    let keys = crate::fleet::grounds::line_keys(text);
                    let lines = crate::fleet::grounds::salted(&keys, "x");
                    let shown = st2.answer_shown("s1", now_ms(), (&lines, "x"), 0);
                    *seen.lock().unwrap() = shown.unwrap();
                    match refusal {
                        Some(e) => CommandResult::err(e),
                        None => ok(),
                    }
                }
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let route = if what == "undo" { "undo" } else { "answer" };
            let path = format!("/fleet/v1/assistant/items/{id}/{route}");
            let body = (what != "undo").then(|| json!({"text": "Done, use B"}));
            let (got, v) = send(&state, "POST", &path, &view, body).await;
            assert_eq!(got == StatusCode::OK, refusal.is_none(), "{what}: {v}");
            assert_eq!(f.replies().len(), 1);
            assert_eq!(*during.lock().unwrap(), Some(fp.clone()), "{what}");
            let kept: Vec<String> = st
                .answers_sent("s1")
                .unwrap()
                .into_iter()
                .map(|a| a.0)
                .collect();
            let want: Vec<String> = refusal
                .is_none()
                .then_some(fp.clone())
                .into_iter()
                .collect();
            assert_eq!(kept, want, "{what} {refusal:?}");
            let on = a(&state).owner_replied_on("s1", &fp);
            assert_eq!(
                on.is_some(),
                refusal != Some(crate::fleet::proto::MOVED_ON),
                "{what} {refusal:?}"
            );
            assert_eq!(a(&state).owner_replied_on("s1", "another"), None, "{what}");
        }
    }

    /// Whatever the session says on the way: an answer goes only to the question it was given to.
    #[tokio::test]
    async fn an_answer_never_goes_to_another_question_in_the_same_words() {
        let at_work = SessionInfo {
            needs: None,
            state: SessionState::Working,
            ..blocked("s1", "default", "o/homelab")
        };
        let ended = SessionInfo {
            state: SessionState::Done,
            ..at_work.clone()
        };
        let merge = "PR #12 (cart) is up.\n\nCan I merge it for you?";
        let drops = "Dropped #12. PR #13 (drops the old table) is up.\n\nCan I merge it for you?";
        let rename = "Do you want me to rename the cart page?";
        let table = "I left the cart page. Do you want me to drop the old table?";
        let peek = |said: &[&str]| Peek {
            said: said.iter().map(|s| (*s).to_owned()).collect(),
            transcript: true,
            ..Peek::default()
        };
        for (s, stall, first, then, status) in [
            (&ended, StallKind::BuriedAsk, rename, "Checked: fine.", 409),
            (&ended, StallKind::Question, merge, drops, 409),
            (&at_work, StallKind::BuriedAsk, merge, drops, 409),
            (&at_work, StallKind::BuriedAsk, rename, table, 409),
            (&ended, StallKind::Question, merge, "Checked: fine.", 409),
            (&at_work, StallKind::BuriedAsk, rename, "Fixed a test.", 200),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![s.clone()]);
            let it = Item {
                stall,
                ..item("default", "s1", ItemKind::Held, None, true)
            };
            let id = insert_for(&state, &it, &peek(&[first]));
            let now = peek(&[first, then]);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(now.clone()),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = Some(json!({"text": "yes"}));
            let (got, _) = send(&state, "POST", &path, &view, body).await;
            assert_eq!(got.as_u16(), status, "{first} / {then}");
            assert_eq!(f.replies().len(), usize::from(status == 200));
        }
    }

    fn with_dialog(said: &str, id: &str, question: &str) -> Peek {
        Peek {
            said: vec![said.to_owned()],
            said_ats: vec![Some(1)],
            transcript: true,
            question: Some(OpenQuestion {
                at: Some(2),
                tool_use_id: id.into(),
                questions: vec![Question {
                    question: question.into(),
                    options: ["A", "B"]
                        .map(|l| pooltime_plugin::QuestionOption {
                            label: l.into(),
                            ..Default::default()
                        })
                        .to_vec(),
                    ..Question::default()
                }],
            }),
            ..Peek::default()
        }
    }

    /// The owner's "Yes" goes to the dialog on the card, or nowhere.
    #[tokio::test]
    async fn an_answer_never_reaches_another_dialog() {
        let table = "The old cart data is still there. Should I delete the old table?";
        let text = Peek {
            question: None,
            ..with_dialog(table, "", "")
        };
        let one = with_dialog(table, "t1", "Continue?");
        for (first, then, status) in [
            (
                &text,
                with_dialog(table, "t1", "Which table layout do you want?"),
                409,
            ),
            (&one, with_dialog(table, "t2", "Drop the database?"), 409),
            (&one, with_dialog(table, "t2", "Continue?"), 409),
            (&one, one.clone(), 200),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            let of = |p: &Peek| SessionInfo {
                needs: (p.question.as_ref())
                    .map(|q| format!("answer: {} (A / B)", q.questions[0].question)),
                state: match p.question {
                    Some(_) => SessionState::Blocked,
                    None => SessionState::Working,
                },
                ..blocked("s1", "default", "o/homelab")
            };
            report_default(&state, vec![of(first)]);
            let it = Item {
                stall: match first.question {
                    Some(_) => StallKind::Question,
                    None => StallKind::BuriedAsk,
                },
                ..item("default", "s1", ItemKind::Held, None, true)
            };
            let id = insert_for(&state, &it, first);
            report_default(&state, vec![of(&then)]);
            let now = then.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(now.clone()),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = Some(json!({"text": "Yes."}));
            let (got, _) = send(&state, "POST", &path, &view, body).await;
            assert_eq!(got.as_u16(), status, "{first:?} / {then:?}");
            assert_eq!(f.replies().len(), usize::from(status == 200));
        }
    }

    /// What the owner answers in a dialog is no word of theirs on another question of its session.
    #[tokio::test]
    async fn an_answer_to_a_dialog_is_none_to_another_question() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        at_a_dialog(&state, false);
        let id = insert_for(
            &state,
            &item("default", "s1", ItemKind::Held, None, true),
            &two_questions(),
        );
        let _f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(two_questions()),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let body = Some(json!({"answers": two_answers()}));
        let (status, v) = send(&state, "POST", &path, &view, body).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let at = a(&state).owner_replied_at("s1");
        assert!(at.is_some());
        let own = stored(&state, id).fingerprint;
        assert_eq!(a(&state).owner_replied_on("s1", &own), at);
        assert_eq!(a(&state).owner_replied_on("s1", "another question"), None);
        let noted = a(&state).store().answers_sent("s1").unwrap();
        assert_eq!(noted, [(own, at.unwrap())]);
    }

    /// Its machine looks once more right before it sends, for the dialog the server saw. Refused
    /// there, nothing went out: the item stays, and the owner did not write there.
    #[tokio::test]
    async fn an_answer_names_its_dialog_and_a_refusal_by_the_machine_is_a_409() {
        for force in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            let s = SessionInfo {
                needs: Some("answer: Continue? (A / B)".into()),
                ..blocked("s1", "default", "o/homelab")
            };
            report_default(&state, vec![s]);
            let one = with_dialog("Two are drawn.", "t1", "Continue?");
            let id = insert_for(
                &state,
                &item("default", "s1", ItemKind::Held, None, true),
                &one,
            );
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(one.clone()),
                Command::Reply { .. } => CommandResult::err(crate::fleet::proto::MOVED_ON),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = Some(json!({"text": "Yes.", "force": force}));
            let (status, v) = send(&state, "POST", &path, &view, body).await;
            assert_eq!(status, StatusCode::CONFLICT);
            assert_eq!(v["code"], "moved_on", "{v}");
            assert!(v["error"].as_str().unwrap().contains("has moved on"));
            assert_eq!(stored(&state, id).resolution, None);
            assert_eq!(a(&state).owner_replied_at("s1"), None);
            let named = f.commands().into_iter().find_map(|c| match c {
                Command::Reply { dialog, .. } => Some(dialog),
                _ => None,
            });
            // Forced, it goes to whatever was open when it was sent.
            assert_eq!(named, Some(Some("t1".to_owned())));
        }
    }

    /// A dialog of two questions, open in the session.
    fn two_questions() -> Peek {
        let q = |question: &str, header: &str, several: bool, labels: [&str; 2]| Question {
            question: question.into(),
            header: Some(header.into()),
            multi_select: several,
            options: labels
                .map(|l| pooltime_plugin::QuestionOption {
                    label: l.into(),
                    ..Default::default()
                })
                .to_vec(),
        };
        Peek {
            transcript: true,
            question: Some(pooltime_plugin::OpenQuestion {
                tool_use_id: "t1".into(),
                questions: vec![
                    q("Which color?", "Color", false, ["Red", "Blue"]),
                    q("Which fruits?", "Fruits", true, ["Apple", "Plum"]),
                ],
                at: None,
            }),
            ..Peek::default()
        }
    }

    fn two_answers() -> Value {
        json!([{"question": "Which color?", "picked": ["Red"], "note": "not too bright"},
               {"question": "Which fruits?", "picked": ["Apple"], "words": "mango, ripe"}])
    }

    /// Reports `s1`, blocked on that dialog, from a machine that takes answers by question or not.
    fn at_a_dialog(state: &FleetState, able: bool) {
        let mut s = blocked("s1", "default", "o/homelab");
        s.dialog_hook = able.then(|| "t1".into());
        let mut caps = ALL.to_vec();
        caps.extend(able.then_some(capability::DIALOG_ANSWERS));
        let r = machine_report("m1", &caps, vec![profile("default", true)], vec![s]);
        state.registry().report("m1", r, Instant::now());
    }

    const AS_ONE: &str = "Color: Red — not too bright\nFruits: Apple, \"mango, ripe\"";

    #[tokio::test]
    async fn each_question_of_a_dialog_gets_its_own_answer() {
        for keeps in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let mut held = item("default", "s1", ItemKind::Held, None, true);
            held.text_stored = keeps;
            let id = insert_for(&state, &held, &two_questions());
            let f = fake(&state, "m1", |c| match c {
                Command::Peek { .. } => peeked(two_questions()),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let of = format!("/fleet/v1/assistant/items/{id}");
            let (_, v) = send(&state, "GET", &of, &view, None).await;
            assert_eq!(v["hook"], true, "{v}");
            let (_, v) = send(&state, "GET", "/fleet/v1/assistant", &view, None).await;
            assert_eq!(v["needs_you"][0]["hook"], true, "{v}");
            let body = json!({"answers": two_answers()});
            let (status, v) =
                send(&state, "POST", &format!("{of}/answer"), &view, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            assert_eq!(v["sent_as"], "answers");
            assert_eq!(v["resolution"], "answered");
            assert!(v.get("hook").is_none());
            assert!(f.replies().is_empty(), "nothing beside it");
            let sent = f.commands().into_iter().find_map(|c| match c {
                Command::Answer {
                    dialog, answers, ..
                } => Some((dialog, serde_json::to_value(answers).unwrap())),
                _ => None,
            });
            assert_eq!(sent, Some(("t1".to_owned(), two_answers())));
            // Kept as the owner's words are.
            let now = stored(&state, id);
            assert_eq!(now.owner_text.as_deref(), keeps.then_some(AS_ONE));
            let kept = serde_json::to_value(&now.answers).unwrap();
            assert_eq!(kept, if keeps { two_answers() } else { json!([]) });
            // None of it ever counts as typed by the owner.
            let later = now_ms() + 60 * 60_000;
            for line in ["mango, ripe", "not too bright", "Red"] {
                let keys = crate::fleet::grounds::line_keys(line);
                assert!(
                    !a(&state)
                        .store()
                        .was_typed("s1", later, &keys, None)
                        .unwrap(),
                    "{line}"
                );
            }
        }
    }

    #[tokio::test]
    async fn with_no_hook_the_answers_go_as_one_message() {
        // A machine that knows nothing of it, and one where no hook waits (any more).
        for able in [false, true] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, able);
            let held = item("default", "s1", ItemKind::Held, None, true);
            let id = insert_for(&state, &held, &two_questions());
            let f = fake(&state, "m1", |c| match c {
                Command::Peek { .. } => peeked(two_questions()),
                Command::Answer { .. } => CommandResult::err(NO_HOOK),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = json!({"answers": two_answers()});
            let (status, v) = send(&state, "POST", &path, &view, Some(body)).await;
            assert_eq!(status, StatusCode::OK, "{v}");
            assert_eq!((&v["sent_as"], v.get("hook")), (&json!("message"), None));
            let sent = f.commands().into_iter().find_map(|c| match c {
                Command::Reply { text, dialog, .. } => Some((text, dialog)),
                _ => None,
            });
            assert_eq!(sent, Some((AS_ONE.to_owned(), Some("t1".to_owned()))));
            assert_eq!(stored(&state, id).answers.len(), 2);
        }
    }

    #[tokio::test]
    async fn answers_that_were_not_used_say_why_and_leave_the_item_open() {
        let two = |v: Value| json!({"answers": v});
        let bad = json!([{"question": "Which color?", "picked": ["Green"]}]);
        for (body, result, status, code) in [
            (
                two(two_answers()),
                ANSWERED_FIRST,
                409,
                json!("answered_first"),
            ),
            (
                two(two_answers()),
                crate::fleet::proto::MOVED_ON,
                409,
                json!("moved_on"),
            ),
            (two(two_answers()), ANSWER_UNSURE, 504, Value::Null),
            (
                two(two_answers()),
                STOPPED_FOR_MOVE,
                409,
                json!("try_again"),
            ),
            (
                two(two_answers()),
                "the answer does not fit the dialog: x",
                400,
                Value::Null,
            ),
            (two(two_answers()), "secret words", 502, Value::Null),
            // Never sent.
            (two(bad), "", 400, Value::Null),
            (two(json!([])), "", 400, Value::Null),
            (
                json!({"answers": two_answers(), "text": "Red"}),
                "",
                400,
                Value::Null,
            ),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let held = item("default", "s1", ItemKind::Held, None, true);
            let id = insert_for(&state, &held, &two_questions());
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(two_questions()),
                _ => CommandResult::err(result),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let (got, v) = send(&state, "POST", &path, &view, Some(body)).await;
            assert_eq!((got.as_u16(), &v["code"]), (status, &code), "{result}: {v}");
            assert!(!v.to_string().contains("secret"), "{v}");
            let sends = |c: &Command| matches!(c, Command::Reply { .. } | Command::Answer { .. });
            let sent = f.commands().iter().filter(|c| sends(c)).count();
            assert_eq!(sent, usize::from(!result.is_empty()), "{result}: once");
            assert_eq!(stored(&state, id).resolution, None);
        }
    }

    /// Posts `body` as a reply to `s1`, which has a dialog open; `answer` is what its machine says to
    /// answers by question, and `reply` to a text. Answers what came back and what was sent.
    async fn replied(
        body: Value,
        able: bool,
        answer: CommandResult,
        reply: CommandResult,
    ) -> (StatusCode, Value, Vec<Command>) {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        at_a_dialog(&state, able);
        let f = fake(&state, "m1", move |c| match c {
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
        use crate::fleet::proto::{IMAGE_REFUSED, ONLY_THERE};
        lock::set_moving("try-again-test", "mini-1");
        lock::set_move_stopped("try-again-test");
        let moving = lock::refuse_reply_if_stopped(&["try-again-test"]).unwrap_err();
        lock::clear_moving("try-again-test");
        let text = json!({"text": "Go on.", "send_id": "a-1"});
        let err = |why: &str| CommandResult::err(why);
        for (why, status, code) in [
            (moving.to_string(), 409, json!("try_again")),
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
        let state = fleet(d.path(), on());
        let s = blocked("s1", "default", "o/homelab");
        let r = machine_report("m1", &[], vec![profile("default", true)], vec![s]);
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
        let state = fleet_with(d.path(), on(), |s| s.stale_after = Duration::from_millis(1));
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

    /// With an id the machine says `ok` to a reply that waits for the session to start.
    #[tokio::test]
    async fn a_reply_that_waits_leaves_its_item_queued() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let would = item(
            "default",
            "s1",
            ItemKind::WouldReply,
            Some("Region B"),
            true,
        );
        let id = insert(&state, &would);
        let _f = fake(&state, "m1", |c| match c {
            Command::Reply { .. } => CommandResult {
                error: Some(format!("{REPLY_QUEUED} but the session did not restart")),
                ..ok()
            },
            c => agent(true)(c),
        });
        let view = token(&state, Role::View, "phone");
        let body = json!({"text": "Region B", "send_id": "a-1"});
        let path = "/fleet/v1/sessions/s1/reply";
        let (status, v) = send(&state, "POST", path, &view, Some(body)).await;
        assert_eq!((status, &v["result"]["ok"]), (StatusCode::OK, &json!(true)));
        let end = Instant::now() + Duration::from_secs(10);
        while stored(&state, id).resolution.is_none() && Instant::now() < end {
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert!(stored(&state, id).queued);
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

    /// A label with a hidden part is no answer the session would know: only its machine can fill it
    /// in, for the hook. So it never goes as a message, forced or not.
    #[tokio::test]
    async fn a_label_with_a_hidden_part_goes_only_to_the_hook() {
        for (hook, force) in [(true, false), (false, false), (true, true)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let mut p = two_questions();
            p.question.as_mut().unwrap().questions[0].options[0].label = "Use •••".into();
            let held = item("default", "s1", ItemKind::Held, None, true);
            let id = insert_for(&state, &held, &p);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(p.clone()),
                Command::Answer { .. } if !hook => CommandResult::err(NO_HOOK),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let post = |label: &str| {
                let answers = json!([{"question": "Which color?", "picked": [label]}]);
                Some(json!({"answers": answers, "force": force}))
            };
            let (got, v) = send(&state, "POST", &path, &view, post("Use •••")).await;
            assert!(f.replies().is_empty(), "{v}");
            if hook && !force {
                assert_eq!((got, &v["sent_as"]), (StatusCode::OK, &json!("answers")));
                continue;
            }
            assert_eq!(got, StatusCode::CONFLICT, "{v}");
            assert_eq!(v["code"], "hidden_label");
            assert!(v["error"].as_str().unwrap().contains("in your own words"));
            assert_eq!(stored(&state, id).resolution, None);
            assert_eq!(a(&state).owner_replied_at("s1"), None);
            // Any other answer goes.
            let (got, v) = send(&state, "POST", &path, &view, post("Blue")).await;
            assert_eq!((got, &v["sent_as"]), (StatusCode::OK, &json!("message")));
        }
    }

    /// An item cuts a long question: an answer that names it so still finds it.
    #[tokio::test]
    async fn an_answer_names_a_question_as_the_item_says_it() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        at_a_dialog(&state, true);
        let mut p = two_questions();
        let long = format!("Which color? {}", "x".repeat(20_000));
        p.question.as_mut().unwrap().questions[0].question = long.clone();
        let held = item("default", "s1", ItemKind::Held, None, true);
        let (id, seen) = (insert_for(&state, &held, &p), p.clone());
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(p.clone()),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let of = format!("/fleet/v1/assistant/items/{id}");
        let snap = state.snapshot();
        let short = asked_of(&snap.sessions[0], &seen, StallKind::Question);
        let short = short.unwrap().dialog[0].question.clone();
        assert!(short.len() < long.len(), "it is shortened");
        let body = json!({"answers": [{"question": short, "picked": ["Red"]}]});
        let (status, v) = send(&state, "POST", &format!("{of}/answer"), &view, Some(body)).await;
        assert_eq!(
            (status, &v["sent_as"]),
            (StatusCode::OK, &json!("answers")),
            "{v}"
        );
        let sent = f.commands().into_iter().find_map(|c| match c {
            Command::Answer { answers, .. } => Some(answers[0].question.clone()),
            _ => None,
        });
        assert_eq!(sent, Some(long));
    }

    /// Two long questions that read the same once cut: an answer to one of them is for neither.
    #[tokio::test]
    async fn a_shortened_name_that_fits_two_questions_is_refused() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        at_a_dialog(&state, true);
        let mut p = two_questions();
        let asks = &mut p.question.as_mut().unwrap().questions;
        for (i, q) in asks.iter_mut().enumerate() {
            q.question = format!("Which one? {} {i}", "x".repeat(20_000));
        }
        let held = item("default", "s1", ItemKind::Held, None, true);
        let (id, seen) = (insert_for(&state, &held, &p), p.clone());
        let f = fake(&state, "m1", move |c| match c {
            Command::Peek { .. } => peeked(p.clone()),
            _ => ok(),
        });
        let s = state.snapshot().sessions.remove(0);
        let short = asked_of(&s, &seen, StallKind::Question).unwrap().dialog;
        assert_eq!(short[0].question, short[1].question);
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let body = json!({"answers": [{"question": short[0].question, "words": "Any."}]});
        let (status, v) = send(&state, "POST", &path, &view, Some(body)).await;
        assert_eq!(status, StatusCode::BAD_REQUEST, "{v}");
        assert!(v["error"].as_str().unwrap().contains("names no question"));
        assert_eq!(f.commands().len(), f.peeks(), "nothing sent");
    }

    /// The owner's answer that a session passes on is noted as one from a view is, with an item or
    /// before there is one, and as if it had never been where nothing went.
    #[tokio::test]
    async fn an_answer_passed_on_is_noted_and_taken_back_when_refused() {
        let own = stall::dialog_of("s1", "t1");
        for (result, listed, went) in [
            ("", true, true),
            ("", false, true),
            (NO_HOOK, true, false),
            (NO_HOOK, false, false),
            (ANSWERED_FIRST, true, false),
            (crate::fleet::proto::MOVED_ON, false, false),
            (STOPPED_FOR_MOVE, true, false),
            (BAD_ANSWER, true, false),
            // It may have arrived.
            (ANSWER_UNSURE, true, true),
            (ANSWER_UNSURE, false, true),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let held = item("default", "s1", ItemKind::Held, None, true);
            let id = listed.then(|| insert_for(&state, &held, &two_questions()));
            let f = fake(&state, "m1", move |_| match result {
                "" => ok(),
                e => CommandResult::err(e),
            });
            a(&state).owner_replied("s1", 5);
            let s = state.snapshot().sessions.remove(0);
            let asked = two_questions().question.unwrap().questions;
            let answers: Vec<DialogAnswer> = serde_json::from_value(two_answers()).unwrap();
            let r = answer_dialog(&state, "laptop", &s, "t1", &asked, answers).await;
            assert_eq!(r.is_ok(), result.is_empty(), "{result}");
            assert!(f.replies().is_empty(), "never a message");
            assert_eq!(f.commands().len(), 1, "{result}");
            let st = a(&state).store();
            let at = a(&state).owner_replied_at("s1").unwrap();
            assert_eq!(at > 5, went, "{result} {listed}");
            let noted = st.answers_sent("s1").unwrap();
            assert_eq!(
                noted,
                if went {
                    vec![(own.clone(), at)]
                } else {
                    vec![]
                }
            );
            assert_eq!(st.seen(&own).unwrap(), result.is_empty(), "{result}");
            if let Some(id) = id {
                let i = stored(&state, id);
                let taken = result.is_empty();
                assert_eq!(i.resolution, taken.then_some(Resolution::Answered));
                assert_eq!(i.owner_text.as_deref(), taken.then_some(AS_ONE));
            }
        }
    }

    /// A second try that finds no hook says nothing of the first, which may have arrived.
    #[tokio::test]
    async fn a_refused_retry_keeps_the_mark_of_an_answer_that_may_have_arrived() {
        let own = stall::dialog_of("s1", "t1");
        for listed in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let held = item("default", "s1", ItemKind::Held, None, true);
            let id = listed.then(|| insert_for(&state, &held, &two_questions()));
            let result = Arc::new(Mutex::new(ANSWER_UNSURE));
            let says = result.clone();
            let f = fake(&state, "m1", move |_| {
                CommandResult::err(*says.lock().unwrap())
            });
            let s = state.snapshot().sessions.remove(0);
            let asked = two_questions().question.unwrap().questions;
            let answers: Vec<DialogAnswer> = serde_json::from_value(two_answers()).unwrap();
            let pass_on = || answer_dialog(&state, "laptop", &s, "t1", &asked, answers.clone());
            let e = pass_on().await.unwrap_err();
            assert_eq!(e.0, StatusCode::GATEWAY_TIMEOUT);
            let first = a(&state).owner_replied_at("s1");
            assert!(first.is_some());
            // The next one is of another time.
            tokio::time::sleep(Duration::from_millis(5)).await;
            *result.lock().unwrap() = NO_HOOK;
            let e = pass_on().await.unwrap_err();
            assert_eq!(e.code(), Some(HOOKLESS));
            assert_eq!(f.commands().len(), 2);
            assert_eq!(a(&state).owner_replied_at("s1"), first, "{listed}");
            assert_eq!(a(&state).owner_replied_on("s1", &own), first, "{listed}");
            // What keeps the session's other questions open.
            let another = a(&state).owner_answered_another("s1", "another question");
            assert_eq!(another, first, "{listed}");
            let noted = a(&state).store().answers_sent("s1").unwrap();
            assert_eq!(noted, [(own.clone(), first.unwrap())]);
            if let Some(id) = id {
                assert_eq!(stored(&state, id).resolution, None);
            }
        }
    }

    /// Its machine goes offline between the look and the answer: nothing went, so the owner did not
    /// write there.
    #[tokio::test]
    async fn an_answer_to_an_offline_machine_is_taken_back() {
        let d = tempfile::tempdir().unwrap();
        let stale = Duration::from_secs(30);
        let state = fleet_with(d.path(), on(), |s| s.stale_after = stale);
        at_a_dialog(&state, true);
        let held = item("default", "s1", ItemKind::Held, None, true);
        let id = insert_for(&state, &held, &two_questions());
        let st = state.clone();
        let f = fake(&state, "m1", move |_| {
            let r = st.registry().report_of("m1").unwrap().clone();
            let long_ago = Instant::now().checked_sub(stale + Duration::from_secs(1));
            let long_ago = long_ago.expect("monotonic clock past the stale window");
            st.registry().report("m1", r, long_ago);
            peeked(two_questions())
        });
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let body = json!({"answers": two_answers()});
        let (status, v) = send(&state, "POST", &path, &view, Some(body)).await;
        assert_eq!(status, StatusCode::CONFLICT, "{v}");
        assert!(v["error"].as_str().unwrap().contains("offline"), "{v}");
        assert_eq!(f.commands().len(), 1, "only the look");
        assert_eq!(a(&state).owner_replied_at("s1"), None);
        assert_eq!(a(&state).owner_answered_another("s1", "another"), None);
        assert!(a(&state).store().answers_sent("s1").unwrap().is_empty());
        assert_eq!(stored(&state, id).resolution, None);
    }

    /// The activity says that a session passed it on, and it says nothing of how right the assistant
    /// was, in its own words or in others: from a view both do.
    #[tokio::test]
    async fn an_answer_passed_on_says_so_and_never_counts_for_a_raise() {
        for (passes_on, reply) in [
            (true, "Red"),
            (true, "Blue"),
            (false, "Red"),
            (false, "Blue"),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let mut p = two_questions();
            p.question.as_mut().unwrap().questions.truncate(1);
            let asked = p.question.clone().unwrap().questions;
            let would = item("default", "s1", ItemKind::WouldReply, Some(reply), true);
            let id = insert_for(&state, &would, &p);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(p.clone()),
                Command::Compare { .. } => compared(true),
                _ => ok(),
            });
            let red = json!([{"question": "Which color?", "picked": ["Red"]}]);
            if passes_on {
                let s = state.snapshot().sessions.remove(0);
                let red = serde_json::from_value(red).unwrap();
                let r = answer_dialog(&state, "laptop", &s, "t1", &asked, red).await;
                assert!(r.is_ok());
                // Time for a compare that must not run.
                tokio::time::sleep(Duration::from_millis(200)).await;
            } else {
                let view = token(&state, Role::View, "phone");
                let path = format!("/fleet/v1/assistant/items/{id}/answer");
                let body = Some(json!({"answers": red}));
                let (status, v) = send(&state, "POST", &path, &view, body).await;
                assert_eq!(status, StatusCode::OK, "{v}");
                until("the outcome", || stored(&state, id).outcome.is_some()).await;
            }
            let i = stored(&state, id);
            assert_eq!(i.resolution, Some(Resolution::Answered));
            assert_eq!(i.outcome, (!passes_on).then_some(Outcome::Matched));
            let compares = usize::from(!passes_on && reply == "Blue");
            assert_eq!(f.compares().len(), compares, "{passes_on} {reply}");
            let figures = a(&state).store().figures("default", "o/homelab", 0);
            assert_eq!(figures.unwrap().shadow_matched, u32::from(!passes_on));
            let log = a(&state).store().activity(10, None, None).unwrap();
            let said = log.iter().find(|e| e.kind == "answered").unwrap();
            assert!(said.by_owner);
            let want = match passes_on {
                true => "You answered, through a session on laptop: Red",
                false => "You answered: Red",
            };
            assert_eq!(said.text, want);
        }
    }

    /// Answers by question to a question in the session's text: one message.
    #[tokio::test]
    async fn answers_to_a_question_in_text_go_as_a_message() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        at_a_dialog(&state, true);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let body =
            json!({"answers": [{"question": "Which region?", "words": "B", "note": "for now"}]});
        let (status, v) = send(&state, "POST", &path, &view, Some(body)).await;
        assert_eq!(
            (status, &v["sent_as"]),
            (StatusCode::OK, &json!("message")),
            "{v}"
        );
        assert_eq!(f.replies(), [("s1".to_owned(), "B — for now".to_owned())]);
    }

    /// One listed after a read that failed is not marked as seen: once answered, it is, or the next
    /// look would list it again.
    #[tokio::test]
    async fn an_answered_question_is_not_listed_again() {
        let queued = "the reply is queued but the session did not restart (x)";
        for (answer, seen) in [
            (ok(), true),
            (CommandResult::err(queued), true),
            (CommandResult::err("no"), false),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
            let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
            let fp = stored(&state, id).fingerprint;
            assert!(!a(&state).store().seen(&fp).unwrap());
            let (st, print) = (state.clone(), fp.clone());
            let _f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(the_peek()),
                Command::Reply { .. } => {
                    // Before it goes, so no look in between lists it.
                    assert!(a(&st).store().seen(&print).unwrap());
                    answer.clone()
                }
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))).await;
            assert_eq!(a(&state).store().seen(&fp).unwrap(), seen);
        }
    }

    /// The machine has the words and could not wake the session: answered, so no other view gives
    /// a second answer. A plain refusal leaves the item open.
    #[tokio::test]
    async fn an_answer_that_waits_for_its_session_is_recorded() {
        let waits =
            "the reply is queued but the session did not restart (no such job); it is sent \
                     when the session next starts";
        for (error, queued) in [(waits, true), ("could not send the reply: no", false)] {
            for kind in [ItemKind::Held, ItemKind::WouldReply] {
                let d = tempfile::tempdir().unwrap();
                let state = fleet(d.path(), on());
                report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
                let id = insert(&state, &item("default", "s1", kind, None, true));
                let f = fake(&state, "m1", move |c| match c {
                    Command::Peek { .. } => peeked(the_peek()),
                    _ => CommandResult::err(error),
                });
                let view = token(&state, Role::View, "phone");
                let path = format!("/fleet/v1/assistant/items/{id}/answer");
                let post = || send(&state, "POST", &path, &view, Some(json!({"text": "use B"})));
                let (status, v) = post().await;
                assert_eq!(status, StatusCode::BAD_GATEWAY);
                assert_eq!(v["code"] == "queued", queued, "{v}");
                let said = v["error"].as_str().unwrap();
                assert_eq!(said.contains("the reply is queued"), queued);
                assert!(
                    !said.contains("no such job"),
                    "the agent's own words stay there"
                );
                let now = stored(&state, id);
                assert_eq!(now.resolution, queued.then_some(Resolution::Answered));
                assert_eq!(now.owner_text.as_deref(), queued.then_some("use B"));
                assert_eq!(now.queued, queued);
                let open = a(&state).store().open_items().unwrap();
                assert_eq!(open.is_empty(), queued);
                let (status, _) = post().await;
                let again = if queued {
                    StatusCode::CONFLICT
                } else {
                    StatusCode::BAD_GATEWAY
                };
                assert_eq!(status, again);
                assert_eq!(f.replies().len(), if queued { 1 } else { 2 });
            }
        }
    }

    #[tokio::test]
    async fn answer_refused_when_the_session_cant_be_checked() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => CommandResult::err("no transcript"),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::CONFLICT);
        assert!(f.replies().is_empty());
        assert_eq!(stored(&state, id).resolution, None);
    }

    #[tokio::test]
    async fn live_question_is_hidden_when_the_session_moved_on() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Watch));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![blocked("w1", "claude-work", "o/work-app")],
        );
        let mut it = item("claude-work", "w1", ItemKind::Held, None, false);
        it.project = "o/work-app".into();
        let id = insert(&state, &it);
        // Now a different question is open.
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => peeked(Peek {
                said: vec!["Should I delete the cache?".into()],
                question: Some(OpenQuestion {
                    at: None,
                    tool_use_id: "t2".into(),
                    questions: vec![Question {
                        question: "Should I delete the cache?".into(),
                        ..Question::default()
                    }],
                }),
                transcript: true,
                ..Peek::default()
            }),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "GET",
            &format!("/fleet/v1/assistant/items/{id}"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(f.peeks(), 1);
        assert_eq!(v["question"], Value::Null, "{v}");
    }

    #[tokio::test]
    async fn live_question_is_not_fetched_for_a_session_at_off() {
        let d = tempfile::tempdir().unwrap();
        // The work profile stays capped at off.
        let state = fleet(d.path(), on());
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![blocked("w1", "claude-work", "o/work-app")],
        );
        let mut it = item("claude-work", "w1", ItemKind::Held, None, false);
        it.project = "o/work-app".into();
        let id = insert(&state, &it);
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "GET",
            &format!("/fleet/v1/assistant/items/{id}"),
            &view,
            None,
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        assert_eq!(v["question"], Value::Null);
        tokio::time::sleep(Duration::from_millis(50)).await;
        assert_eq!(f.peeks(), 0, "an off session is never read");
    }

    /// The images of an answer go with its words, as a reply's do, however large the reply route
    /// takes them, and once.
    #[tokio::test]
    async fn an_answers_images_go_with_it_once() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let it = item("default", "s1", ItemKind::WouldReply, Some("use A"), true);
        let id = insert(&state, &it);
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let data = "A".repeat(3 << 20);
        let body = json!({"text": "use A", "images": [{"id": 1, "ext": "png", "data": data}]});
        let (status, v) = send(&state, "POST", &path, &view, Some(body.clone())).await;
        assert_eq!(
            (status, &v["resolution"]),
            (StatusCode::OK, &json!("answered"))
        );
        let (again, _) = send(&state, "POST", &path, &view, Some(body)).await;
        assert_eq!(again, StatusCode::CONFLICT);
        let sent = f.commands().into_iter().filter_map(|c| match c {
            Command::Reply { text, images, .. } => Some((text, images)),
            _ => None,
        });
        let [(text, images)] = &sent.collect::<Vec<_>>()[..] else {
            panic!("one reply");
        };
        assert_eq!((text.as_str(), images.len()), ("use A", 1));
        assert_eq!(
            (images[0].ext.as_str(), images[0].data.len()),
            ("png", 3 << 20)
        );
        // With an image it is not the assistant's own reply agreed to as it was.
        until("the compare's outcome", || {
            stored(&state, id).outcome.is_some()
        })
        .await;
        assert_eq!(f.compares().len(), 1);
    }

    #[tokio::test]
    async fn two_answers_at_once_send_one_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let (one, two) = tokio::join!(
            send(&state, "POST", &path, &view, Some(json!({"text": "use A"}))),
            send(&state, "POST", &path, &view, Some(json!({"text": "use B"}))),
        );
        let mut statuses = [one.0, two.0];
        statuses.sort();
        assert_eq!(statuses, [StatusCode::OK, StatusCode::CONFLICT]);
        assert_eq!(f.replies().len(), 1, "exactly one reply");
        assert_eq!(stored(&state, id).resolution, Some(Resolution::Answered));
    }

    #[tokio::test]
    async fn answer_is_recorded_even_if_the_view_goes_away() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        // An agent that answers peeks at once and keeps the reply's id to answer later.
        let reply_id: Arc<Mutex<Option<String>>> = Arc::default();
        let (st, slot) = (state.clone(), reply_id.clone());
        let agent_task = tokio::spawn(async move {
            loop {
                // Taken first: the registry lock must not be held while answering.
                let cmds = st.registry().take_commands("m1");
                for q in cmds {
                    match q.command {
                        Command::Peek { .. } => {
                            st.registry()
                                .complete("m1", &q.id, peeked(the_peek()), Instant::now());
                        }
                        Command::Reply { .. } => *slot.lock().unwrap() = Some(q.id),
                        _ => {}
                    }
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let req = send(&state, "POST", &path, &view, Some(json!({"text": "use B"})));
        // The view hangs up once the reply is on its way (the request future is dropped).
        tokio::select! {
            _ = req => panic!("the reply was never answered"),
            _ = until("the reply to go out", || reply_id.lock().unwrap().is_some()) => {}
        }
        let rid = reply_id.lock().unwrap().clone().unwrap();
        assert!(
            state.registry().complete("m1", &rid, ok(), Instant::now()),
            "the send is still waiting for its answer"
        );
        until("the answer to be recorded", || {
            stored(&state, id).resolution == Some(Resolution::Answered)
        })
        .await;
        agent_task.abort();
    }

    #[tokio::test]
    async fn machine_token_is_refused_on_view_routes() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let m = token(&state, Role::Machine, "m1");
        let item_path = format!("/fleet/v1/assistant/items/{id}");
        let calls: Vec<(&str, String, Option<Value>)> = vec![
            ("GET", "/fleet/v1/assistant".into(), None),
            ("GET", item_path.clone(), None),
            (
                "POST",
                format!("{item_path}/answer"),
                Some(json!({"text": "B"})),
            ),
            ("POST", format!("{item_path}/undo"), None),
            ("POST", format!("{item_path}/wrong"), None),
            ("POST", format!("{item_path}/dismiss"), None),
            ("POST", format!("{item_path}/restore"), None),
            ("GET", "/fleet/v1/assistant/projects".into(), None),
            (
                "PUT",
                "/fleet/v1/assistant/settings".into(),
                Some(json!({"project": "o/homelab", "level": "safe"})),
            ),
            (
                "POST",
                "/fleet/v1/assistant/pause".into(),
                Some(json!({"paused": true})),
            ),
            ("GET", "/fleet/v1/assistant/activity".into(), None),
            (
                "POST",
                "/fleet/v1/assistant/sessions/s1/driving".into(),
                Some(json!({"driving": true})),
            ),
        ];
        for (method, path, body) in calls {
            let (status, _) = send(&state, method, &path, &m, body.clone()).await;
            assert_eq!(status, StatusCode::FORBIDDEN, "{method} {path}");
            let (status, _) = send(&state, method, &path, "ptf_nonsense", body).await;
            assert_eq!(status, StatusCode::UNAUTHORIZED, "{method} {path}");
        }
        assert_eq!(stored(&state, id).resolution, None);
        assert!(!a(&state).store().paused().unwrap());
        assert!(a(&state).store().settings().unwrap().is_empty());
    }
    // ---- the owner's reply through the generic route, confirm, suggestions ----

    /// Peeks show [`the_peek`], replies succeed, compares say `matched` with `ask`, the rest
    /// succeed.
    fn agent_asking(
        matched: bool,
        ask: Option<AskType>,
    ) -> impl Fn(&Command) -> CommandResult + Send + Sync + 'static {
        move |c| match c {
            Command::Peek { .. } => peeked(the_peek()),
            Command::Compare { .. } => CommandResult {
                ok: true,
                compare: Some(CompareVerdict {
                    matched,
                    reason: "same region".into(),
                    owner_ask_type: ask,
                }),
                ..CommandResult::default()
            },
            _ => ok(),
        }
    }

    #[tokio::test]
    async fn a_generic_reply_to_a_shadow_session_resolves_and_compares_its_would_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let f = fake(&state, "m1", agent_asking(true, Some(AskType::None)));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        until("the compare's outcome", || {
            stored(&state, id).outcome == Some(Outcome::Matched)
        })
        .await;
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.owner_text.as_deref(), Some("use B"));
        assert_eq!(it.owner_always_ask, Some(false));
        assert_eq!(f.replies(), vec![("s1".to_string(), "use B".to_string())]);
        match &f.compares()[..] {
            [Command::Compare {
                session_id,
                question,
                owner_text,
                would_text,
                ..
            }] => {
                assert_eq!(session_id, "s1");
                assert_eq!(question, "Which region?");
                assert_eq!(owner_text, "use B");
                assert_eq!(would_text, "Region B");
            }
            other => panic!("expected one compare, got {other:?}"),
        }
    }

    #[tokio::test]
    async fn a_slow_peek_does_not_hold_up_the_owners_generic_reply() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        // The machine never answers the peek (within the 60 s command wait).
        let f = fake(&state, "m1", |c| match c {
            Command::Peek { .. } => CommandResult::err(SILENT),
            _ => ok(),
        });
        let view = token(&state, Role::View, "phone");
        let started = Instant::now();
        let (status, v) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert!(
            started.elapsed() < Duration::from_secs(20),
            "{:?}",
            started.elapsed()
        );
        assert_eq!(f.replies(), vec![("s1".to_string(), "use B".to_string())]);
        // Not compared: the peek timed out.
        assert!(f.compares().is_empty());
        assert_eq!(stored(&state, id).outcome, None);
    }

    #[tokio::test]
    async fn a_generic_reply_after_the_session_moved_on_compares_nothing() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        // Made for an earlier stall: the session has said more since.
        let earlier = Peek {
            said: vec!["Which zone?".into()],
            ..the_peek()
        };
        let id = insert_for(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
            &earlier,
        );
        let f = fake(&state, "m1", agent_asking(true, Some(AskType::None)));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/s1/reply",
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        tokio::time::sleep(Duration::from_millis(100)).await;
        assert!(f.compares().is_empty());
        let it = stored(&state, id);
        assert_eq!((it.resolution, it.outcome), (None, None));
    }

    #[tokio::test]
    async fn a_generic_reply_to_a_no_store_session_compares_with_no_text_on_disk() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), work_raised(Level::Shadow));
        report(
            &state,
            "m1",
            vec![profile("claude-work", false)],
            vec![blocked("w1", "claude-work", "o/homelab")],
        );
        // As after a restart: the item's text is in neither the db nor memory.
        let id = insert(
            &state,
            &Item {
                safe_would_send: Some(true),
                ..item(
                    "claude-work",
                    "w1",
                    ItemKind::WouldReply,
                    Some("UNIQUE-WOULD"),
                    false,
                )
            },
        );
        // Its in-memory text, as the loop keeps it.
        a(&state).keep_text(
            id,
            ItemText {
                reply: Some("UNIQUE-WOULD".into()),
                created_at: now_ms(),
                ..Default::default()
            },
        );
        let f = fake(&state, "m1", agent_asking(false, Some(AskType::Money)));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            "/fleet/v1/sessions/w1/reply",
            &view,
            Some(json!({"text": "UNIQUE-OWNER-REPLY"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        until("the compare's outcome", || {
            stored(&state, id).outcome == Some(Outcome::Differed)
        })
        .await;
        let it = stored(&state, id);
        assert_eq!(it.resolution, Some(Resolution::Answered));
        assert_eq!(it.owner_text, None);
        // The compare said the owner's answer was about money: it blocks a raise.
        assert_eq!(it.owner_always_ask, Some(true));
        match &f.compares()[..] {
            [Command::Compare {
                question,
                owner_text,
                would_text,
                ..
            }] => {
                // The question came live from the session: used, never stored.
                assert_eq!(question, "Which region?");
                assert_eq!(owner_text, "UNIQUE-OWNER-REPLY");
                assert_eq!(would_text, "UNIQUE-WOULD");
            }
            other => panic!("expected one compare, got {other:?}"),
        }
        let figures = a(&state)
            .store()
            .figures("claude-work", "o/homelab", 0)
            .unwrap();
        assert_eq!(figures.differed_always_ask, 1);
        assert_eq!(figures.safe_always_ask, 1);
        drop(state);
        assert_nowhere(d.path(), "UNIQUE");
    }

    #[tokio::test]
    async fn a_compare_from_an_older_agent_leaves_the_ask_type_unknown() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item(
                "default",
                "s1",
                ItemKind::WouldReply,
                Some("Region B"),
                true,
            ),
        );
        let _f = fake(&state, "m1", agent_asking(true, None));
        let view = token(&state, Role::View, "phone");
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        until("the compare's outcome", || {
            stored(&state, id).outcome == Some(Outcome::Matched)
        })
        .await;
        assert_eq!(stored(&state, id).owner_always_ask, None);
    }

    #[tokio::test]
    async fn confirm_keeps_a_sent_reply_and_matches_a_would_reply_by_hand() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        let sent = insert(
            &state,
            &Item {
                level: Level::Safe,
                ..item("default", "s1", ItemKind::Handled, Some("go"), true)
            },
        );
        let would = insert(
            &state,
            &item("default", "s1", ItemKind::WouldReply, Some("B"), true),
        );
        let held = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let post = |path: String| {
            let (state, view) = (state.clone(), view.clone());
            async move { send(&state, "POST", &path, &view, None).await }
        };
        let (status, v) = post(format!("/fleet/v1/assistant/items/{sent}/confirm")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(v["outcome"], "kept");
        let (status, v) = post(format!("/fleet/v1/assistant/items/{would}/confirm")).await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let it = stored(&state, would);
        assert_eq!(it.outcome, Some(Outcome::Matched));
        assert_eq!(it.owner_always_ask, Some(false));
        assert_eq!(it.resolution, None, "still open: the session still waits");
        // A held item is neither.
        let (status, _) = post(format!("/fleet/v1/assistant/items/{held}/confirm")).await;
        assert_eq!(status, StatusCode::CONFLICT);
        // No model ran for any of it.
        assert!(f.compares().is_empty());
        let figures = a(&state)
            .store()
            .figures("default", "o/homelab", 0)
            .unwrap();
        assert_eq!((figures.kept, figures.unreviewed), (1, 0));
        assert_eq!(figures.shadow_matched, 1);
        // An undone reply cannot be confirmed.
        a(&state)
            .store()
            .resolve(sent, Resolution::Undone, now_ms())
            .unwrap();
        let (status, _) = post(format!("/fleet/v1/assistant/items/{sent}/confirm")).await;
        assert_eq!(status, StatusCode::CONFLICT);
    }

    #[tokio::test]
    async fn wrong_on_a_would_reply_is_the_owners_differed() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let id = insert(
            &state,
            &item("default", "s1", ItemKind::WouldReply, Some("B"), true),
        );
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let (status, v) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/wrong"),
            &view,
            Some(json!({"text": "A is cheaper"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK, "{v}");
        let it = stored(&state, id);
        assert_eq!(it.outcome, Some(Outcome::Differed));
        assert_eq!(it.owner_always_ask, None);
        assert_eq!(it.wrong_note.as_deref(), Some("A is cheaper"));
        assert!(f.compares().is_empty() && f.replies().is_empty());
        // A later compare (an answer) does not overwrite the owner's own verdict.
        let (status, _) = send(
            &state,
            "POST",
            &format!("/fleet/v1/assistant/items/{id}/answer"),
            &view,
            Some(json!({"text": "use B"})),
        )
        .await;
        assert_eq!(status, StatusCode::OK);
        until("the compare", || !f.compares().is_empty()).await;
        tokio::time::sleep(Duration::from_millis(50)).await;
        let it = stored(&state, id);
        assert_eq!(it.outcome, Some(Outcome::Differed));
        // The answer is kept beside the owner's note, not over it.
        assert_eq!(it.owner_text.as_deref(), Some("use B"));
        assert_eq!(it.wrong_note.as_deref(), Some("A is cheaper"));
    }

    #[tokio::test]
    async fn a_dismissed_suggestion_stays_hidden_until_its_figures_grow() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![working("s1", "default", "o/homelab")]);
        set_project(&state, "default", "o/homelab", Level::Shadow, Care::Normal);
        let matched = |n: usize| {
            for k in 0..n {
                a(&state)
                    .store()
                    .insert_item(&Item {
                        outcome: Some(Outcome::Matched),
                        owner_always_ask: Some(false),
                        safe_would_send: Some(true),
                        fingerprint: format!("m{k}-{}", now_ms()),
                        ..item("default", "old", ItemKind::WouldReply, Some("B"), true)
                    })
                    .unwrap();
            }
        };
        let view = token(&state, Role::View, "phone");
        let suggestion = || {
            let (state, view) = (state.clone(), view.clone());
            async move {
                let (_, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
                v.as_array()
                    .unwrap()
                    .iter()
                    .find(|p| p["project"] == "o/homelab")
                    .unwrap()["suggestion"]
                    .clone()
            }
        };
        let dismiss = || {
            let (state, view) = (state.clone(), view.clone());
            async move {
                send(
                    &state,
                    "POST",
                    "/fleet/v1/assistant/projects/suggestion/dismiss",
                    &view,
                    Some(json!({"profile": "default", "project": "o/homelab"})),
                )
                .await
            }
        };
        // Nothing to dismiss yet.
        assert_eq!(dismiss().await.0, StatusCode::CONFLICT);
        matched(15);
        assert_eq!(suggestion().await, json!({"raise": "safe"}));
        let (status, v) = dismiss().await;
        assert_eq!(status, StatusCode::OK, "{v}");
        assert_eq!(suggestion().await, Value::Null);
        // A few more decisions are not news.
        matched(5);
        assert_eq!(suggestion().await, Value::Null);
        // Fifteen more than when it was dismissed are.
        matched(10);
        assert_eq!(suggestion().await, json!({"raise": "safe"}));
        let log = a(&state).store().activity(10, None, None).unwrap();
        assert!(log
            .iter()
            .any(|e| e.kind == "suggestion_dismissed" && e.by_owner));
    }

    #[tokio::test]
    async fn projects_carry_the_summary() {
        use crate::fleet::proto::ProjectSummary;
        use crate::fleet::server::assistant::Standing;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let view = token(&state, Role::View, "laptop");
        let key = |p: &str| ("default".to_owned(), p.to_owned());
        for (p, level) in [("o/shop", Level::Shadow), ("o/site", Level::Watch)] {
            let scope = Scope::Project {
                profile: "default".into(),
                project: p.into(),
            };
            let set = Setting {
                level: Some(level),
                care: None,
                set_at: 1,
            };
            a(&state).store().set(&scope, &set).unwrap();
            let standing = Standing {
                text: Some(ProjectSummary {
                    overall: Some("The cart waits on you.".into()),
                    moving: None,
                }),
                at: 77,
                stale: true,
            };
            a(&state).keep_standing(key(p), standing);
        }
        let (status, v) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        assert_eq!(status, StatusCode::OK);
        let row = |p: &str| {
            v.as_array()
                .unwrap()
                .iter()
                .find(|r| r["project"] == p)
                .unwrap()
                .clone()
        };
        let shop = row("o/shop");
        assert_eq!(shop["overall"], "The cart waits on you.");
        assert_eq!(
            (&shop["summary_at"], &shop["summary_stale"]),
            (&json!(77), &json!(true))
        );
        assert!(shop.get("moving").is_none());
        // Nor does an account under the same name that is kept out hide what is said of the
        // other, whichever is listed first.
        for (m, pooled) in [("a", false), ("b", true), ("c", false)] {
            let r = crate::fleet::proto::MachineReport {
                machine: m.into(),
                profiles: vec![crate::fleet::proto::ProfileInfo {
                    id: "default".into(),
                    default: true,
                    pooled,
                    ..Default::default()
                }],
                sessions: vec![crate::fleet::proto::SessionInfo {
                    session_id: m.into(),
                    project: "o/shop".into(),
                    profile: Some("default".into()),
                    ..Default::default()
                }],
                ..Default::default()
            };
            let now = std::time::Instant::now();
            state.registry().report(m, r, now);
        }
        let (_, two) = send(&state, "GET", "/fleet/v1/assistant/projects", &view, None).await;
        let rows = two.as_array().unwrap();
        let shop = rows.iter().find(|r| r["project"] == "o/shop").unwrap();
        assert_eq!(
            (&shop["sessions"], &shop["summary_at"]),
            (&json!(3), &json!(77))
        );
        // At a level that runs no model there is none, and an older view sees the row it knows.
        let site = row("o/site");
        for f in ["overall", "moving", "summary_at", "summary_stale"] {
            assert!(site.get(f).is_none(), "{f}");
        }
    }

    /// The one question of a job's dialog, with an option that asks for its steps.
    fn a_job() -> (Item, Peek) {
        let option = |label: &str, means| crate::fleet::proto::DialogOption {
            label: label.into(),
            description: None,
            means: Some(means),
        };
        let mut job = item("default", "s1", ItemKind::Held, None, true);
        job.question = Some("Is the form set?".into());
        job.brief = Some(crate::fleet::proto::ItemBrief {
            job: Some(true),
            dialog: vec![crate::fleet::proto::DialogQuestion {
                header: "Form".into(),
                question: "Is the form set?".into(),
                options: vec![
                    option("Done, it is set", OptionMeans::Done),
                    option("Wait until I say", OptionMeans::Later),
                    option("Ask it first: what exactly to do?", OptionMeans::Ask),
                ],
                pick: vec![2],
                ..Default::default()
            }],
            ..Default::default()
        });
        job.ask = Some(SessionAsk::owed(vec![ask::Missing::Steps], Askable::Yes));
        let mut p = with_dialog("The form is yours.", "t1", "Is the form set?");
        p.question.as_mut().unwrap().questions[0].options = vec![pooltime_plugin::QuestionOption {
            label: "Done, it is set".into(),
            ..Default::default()
        }];
        job.asked = Some(AskedOf {
            text: "The form is yours.".into(),
            dialog: vec![crate::fleet::server::assistant::store::AskedQuestion {
                question: "Is the form set?".into(),
                ..Default::default()
            }],
            ..AskedOf::default()
        });
        (job, p)
    }

    /// The one item of `list` in the overview.
    async fn listed(state: &Arc<FleetState>, list: &str) -> Option<Value> {
        let view = token(state, Role::View, "laptop");
        let (got, v) = send(state, "GET", "/fleet/v1/assistant", &view, None).await;
        assert_eq!(got, StatusCode::OK);
        v[list].as_array().and_then(|l| l.first()).cloned()
    }

    #[tokio::test]
    async fn a_job_put_off_stays_listed_until_it_is_done_or_taken_off() {
        for ends in ["done", "dismiss"] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, true);
            let (job, peek) = a_job();
            let id = insert_for(&state, &job, &peek);
            let shows = Arc::new(Mutex::new(peek));
            let now = shows.clone();
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(now.lock().unwrap().clone()),
                _ => ok(),
            });
            let view = token(&state, Role::View, "phone");
            let of = format!("/fleet/v1/assistant/items/{id}");
            let answer = format!("{of}/answer");
            let post = |label: &str| {
                let answers = json!([{"question": "Is the form set?", "picked": [label]}]);
                Some(json!({ "answers": answers }))
            };
            // The option that asks is no answer.
            const ASK: &str = "Ask it first: what exactly to do?";
            for ask in [post(ASK), Some(json!({ "text": ASK }))] {
                let (got, _) = send(&state, "POST", &answer, &view, ask).await;
                assert_eq!(got, StatusCode::BAD_REQUEST);
            }
            assert!(f.replies().is_empty());
            // It goes to the session, and the job is no longer waiting for the owner.
            let done = json!({"text": "Wait until I say"});
            let (got, v) = send(&state, "POST", &answer, &view, Some(done)).await;
            assert_eq!(got, StatusCode::OK, "{v}");
            assert_eq!(v["later"]["text"], "Wait until I say");
            assert_eq!(v["answers"][0]["picked"], json!(["Wait until I say"]));
            assert_eq!(listed(&state, "needs_you").await, None);
            assert_eq!(listed(&state, "jobs").await.unwrap()["id"], id);
            assert_eq!(f.replies().len(), 1);
            if ends == "dismiss" {
                let dismiss = format!("{of}/dismiss");
                let (got, _) = send(&state, "POST", &dismiss, &view, None).await;
                assert_eq!(got, StatusCode::OK);
                assert_eq!(listed(&state, "jobs").await, None);
                let (got, _) = send(&state, "POST", &dismiss, &view, None).await;
                assert_eq!(got, StatusCode::CONFLICT);
                continue;
            }
            // Put off again: nothing is sent.
            let later = Some(json!({"text": "Not yet"}));
            let (_, v) = send(&state, "POST", &answer, &view, later).await;
            assert_eq!(v["later"]["text"], "Not yet", "{v}");
            assert_eq!(v["sent_as"], "kept");
            assert_eq!(f.replies().len(), 1);
            // Not while a dialog is open there, which would take it as its own answer.
            let (got, v) = send(&state, "POST", &answer, &view, post("Done, it is set")).await;
            assert_eq!((got, &v["code"]), (StatusCode::CONFLICT, &json!("dialog")));
            assert_eq!(f.replies().len(), 1);
            *shows.lock().unwrap() = the_peek();
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            // More than that goes there, and the job stays.
            const MORE: &str = "Not now, cancel the store upload first and tell me when it is off";
            let noted = json!({"answers": [{"question": "Is the form set?",
                "picked": ["Wait until I say"], "note": "the name is wrong"}]});
            for (n, more) in [json!({ "text": MORE }), noted].into_iter().enumerate() {
                let (got, v) = send(&state, "POST", &answer, &view, Some(more)).await;
                assert_eq!(
                    (got, &v["sent_as"]),
                    (StatusCode::OK, &json!("message")),
                    "{v}"
                );
                assert_eq!(f.replies().len(), 2 + n);
                assert_eq!(listed(&state, "jobs").await.unwrap()["id"], id);
            }
            assert!(f.replies()[1].1.ends_with(MORE));
            assert!(f.replies()[2].1.contains("the name is wrong"));
            let (got, v) = send(&state, "POST", &answer, &view, post("Done, it is set")).await;
            assert_eq!(got, StatusCode::OK, "{v}");
            let went = f.replies().pop().unwrap().1;
            assert_eq!(went, "You asked: \"Is the form set?\"\n\nDone, it is set");
            assert_eq!(v["later"], Value::Null);
            assert_eq!(listed(&state, "jobs").await, None);
            let (got, _) = send(&state, "POST", &answer, &view, post("Done, it is set")).await;
            assert_eq!(got, StatusCode::CONFLICT, "once");
        }
    }

    /// A picture says something, also beside a bare "Later".
    #[tokio::test]
    async fn later_with_a_picture_goes_to_the_session() {
        for picture in [true, false] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            let (job, _) = a_job();
            let id = insert(&state, &job);
            let st = a(&state).store();
            st.resolve(id, Resolution::Answered, now_ms()).unwrap();
            let later = SaidAt {
                at: now_ms(),
                text: "Later".into(),
            };
            st.set_later(id, Some(&later)).unwrap();
            let f = fake(&state, "m1", agent(true));
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let mut body = json!({"text": "Later"});
            if picture {
                body["images"] = json!([{"id": 1, "ext": "png", "data": "AAAA"}]);
            }
            let (got, v) = send(&state, "POST", &path, &view, Some(body)).await;
            assert_eq!(got, StatusCode::OK, "{v}");
            assert_eq!(v["sent_as"] == json!(KEPT), !picture, "{v}");
            let images = f.commands().into_iter().filter_map(|c| match c {
                Command::Reply { images, .. } => Some(images.len()),
                _ => None,
            });
            assert_eq!(
                images.collect::<Vec<_>>(),
                if picture { vec![1] } else { vec![] }
            );
        }
    }

    /// An answer to a job put off says of what it is, and only the session's words are its own.
    #[tokio::test]
    async fn an_answer_to_an_old_job_never_goes_bare() {
        for (question, text, what, front) in [
            (
                Some("Is the form set?"),
                "The form is yours. Is the form set?",
                Some("Set the form"),
                Some("You asked: \"Is the form set?\""),
            ),
            // The judge's wording.
            (
                Some("Is the form set?"),
                "The form is yours.",
                Some("Set the form"),
                Some("About what you asked of me before (Set the form):"),
            ),
            (
                None,
                "The form is yours.",
                Some("Set the form"),
                Some("About what you asked of me before (Set the form):"),
            ),
            (None, "The form is yours.", None, None),
        ] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            report_default(&state, vec![working("s1", "default", "o/homelab")]);
            let (mut job, _) = a_job();
            job.question = question.map(str::to_owned);
            job.asked = Some(AskedOf {
                text: text.into(),
                ..AskedOf::default()
            });
            job.brief.as_mut().unwrap().job_what = what.map(str::to_owned);
            let id = insert(&state, &job);
            let st = a(&state).store();
            st.resolve(id, Resolution::Answered, now_ms()).unwrap();
            let later = SaidAt {
                at: now_ms(),
                text: "Later".into(),
            };
            st.set_later(id, Some(&later)).unwrap();
            let f = fake(&state, "m1", agent(true));
            let view = token(&state, Role::View, "phone");
            let path = format!("/fleet/v1/assistant/items/{id}/answer");
            let body = Some(json!({"text": "Done, it is set"}));
            let (got, v) = send(&state, "POST", &path, &view, body).await;
            match front {
                Some(front) => {
                    assert_eq!(got, StatusCode::OK, "{v}");
                    assert_eq!(f.replies()[0].1, format!("{front}\n\nDone, it is set"));
                }
                None => {
                    assert_eq!(got, StatusCode::CONFLICT, "{v}");
                    assert!(f.replies().is_empty());
                    assert!(listed(&state, "jobs").await.is_some(), "it stays");
                }
            }
        }
    }

    /// With a hook beside its dialog a session can be asked for the steps through that, in words
    /// that say they are no answer; without one, still not.
    #[tokio::test]
    async fn a_session_at_a_dialog_is_asked_through_its_hook() {
        for (hook, takes) in [(true, true), (true, false), (false, false)] {
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), on());
            at_a_dialog(&state, hook);
            let (job, peek) = a_job();
            let id = insert_for(&state, &job, &peek);
            let f = fake(&state, "m1", move |c| match c {
                Command::Peek { .. } => peeked(peek.clone()),
                Command::Answer { .. } if !takes => CommandResult::err(NO_HOOK),
                _ => ok(),
            });
            let (got, v) = ask_it(&state, id).await;
            assert!(f.replies().is_empty(), "never as a message");
            let sent = f.commands().into_iter().find_map(|c| match c {
                Command::Answer { answers, .. } => Some(answers),
                _ => None,
            });
            assert_eq!(sent.is_some(), hook);
            let state_now = stored(&state, id).ask.unwrap().state;
            if takes {
                assert_eq!(got, StatusCode::OK, "{v}");
                assert_eq!(state_now, AskState::Waiting);
                let words = sent.unwrap()[0].words.clone().unwrap();
                assert!(ask::is_ask(&words) && words.contains("no answer and no approval"));
            } else {
                assert_eq!((got, &v["code"]), (StatusCode::CONFLICT, &json!("dialog")));
                assert_eq!(state_now, AskState::Barred);
            }
            assert_eq!(stored(&state, id).resolution, None);
        }
    }

    #[tokio::test]
    async fn what_the_owner_looked_at_is_known_to_every_view() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        let id = insert(&state, &item("default", "s1", ItemKind::Held, None, true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/looked");
        let (got, v) = send(&state, "POST", &path, &view, None).await;
        assert_eq!(got, StatusCode::OK, "{v}");
        let first = v["looked_at"].clone();
        assert!(first.is_u64() && v["job_seen_at"].is_null());
        let (_, v) = send(&state, "POST", &path, &view, Some(json!({"job": true}))).await;
        assert!(v["job_seen_at"].is_u64());
        let (_, v) = send(&state, "POST", &path, &view, None).await;
        assert_eq!(v["looked_at"], first, "the first time counts");
        let agent = token(&state, Role::Machine, "m1");
        let (got, _) = send(&state, "POST", &path, &agent, None).await;
        assert_eq!(got, StatusCode::FORBIDDEN);
    }

    /// Several questions the assistant made of a text get their answers under their names.
    #[tokio::test]
    async fn answers_to_a_dialog_of_the_assistants_go_as_one_message() {
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), on());
        report_default(&state, vec![blocked("s1", "default", "o/homelab")]);
        let q = |header: &str, question: &str| crate::fleet::proto::DialogQuestion {
            header: header.into(),
            question: question.into(),
            ..Default::default()
        };
        let mut held = item("default", "s1", ItemKind::Held, None, true);
        held.brief = Some(crate::fleet::proto::ItemBrief {
            dialog: vec![q("Colour", "Which colour?"), q("Size", "Which size?")],
            ..Default::default()
        });
        let id = insert(&state, &held);
        let f = fake(&state, "m1", agent(true));
        let view = token(&state, Role::View, "phone");
        let path = format!("/fleet/v1/assistant/items/{id}/answer");
        let body = json!({"answers": [{"question": "Which colour?", "picked": ["Green"]},
            {"question": "Which size?", "words": "as wide as the card"}]});
        let (got, v) = send(&state, "POST", &path, &view, Some(body)).await;
        assert_eq!(got, StatusCode::OK, "{v}");
        let said = f.replies()[0].1.clone();
        assert!(said.starts_with("Colour: Green\nSize: "), "{said}");
        assert_eq!(stored(&state, id).answers.len(), 2);
    }
}
