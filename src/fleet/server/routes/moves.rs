//! `POST /fleet/v1/sessions/{id}/move` and `/fleet/v1/moves/*`: a view asks for a session to
//! move to another machine, follows it and can abort it until the commit; the source machine
//! uploads the session's pack ([`crate::fleet::server::moves`]).

use std::time::{Instant, SystemTime};

use axum::extract::{Path, State};
use axum::http::{HeaderMap, StatusCode};
use axum::response::{IntoResponse, Response};
use axum::Json;
use bytes::Bytes;
use serde::Deserialize;
use serde_json::json;

use super::uploads::uploads;
use super::{authorize, json_body, ApiError, Shared};
use crate::fleet::claude::rewind::{parse_version, TESTED_BELOW, TESTED_FROM};
use crate::fleet::proto::{
    capability, valid_move_id, CheckFinding, CheckKind, GitRoutes, MoveStep, UploadRequest,
    UploadStatus,
};
use crate::fleet::server::auth::Role;
use crate::fleet::server::moves::{abort_refusal, new_move_id, MoveEvent, MoveRecord, SOURCE_AWAY};
use crate::fleet::server::placement::{self, Target, Work};

#[derive(Deserialize)]
struct MoveRequest {
    /// Empty or missing: the machine placement picks.
    #[serde(default)]
    to: String,
    #[serde(default)]
    force: bool,
    /// Only check the move: nothing is moved ([`crate::fleet::proto::server_capability::MOVE_CHECK`]).
    #[serde(default)]
    check: bool,
    /// What the session will do there (`light` or `build`), for the machine placement picks.
    /// Absent: `light` for an automated one or an assistant, else as its project's weight says.
    #[serde(default)]
    work: Option<Work>,
}

fn conflict(m: impl Into<String>) -> ApiError {
    ApiError::new(StatusCode::CONFLICT, m)
}

/// Moving is tested on the same Claude Code range as rewind; a target older than the source is
/// refused unless forced.
fn check_versions(
    (from, source): (&str, Option<&str>),
    (to, target): (&str, Option<&str>),
    force: bool,
) -> Result<(), ApiError> {
    let (a, b, c) = TESTED_FROM;
    let (x, y, _) = TESTED_BELOW;
    let mut parsed = Vec::new();
    for (m, v) in [(from, source), (to, target)] {
        let Some(p) = v.and_then(parse_version) else {
            return Err(conflict(format!(
                "could not read machine {m}'s Claude Code version"
            )));
        };
        if p < TESTED_FROM || p >= TESTED_BELOW {
            return Err(conflict(format!(
                "moving is tested with Claude Code {a}.{b}.{c} up to (not including) {x}.{y}; \
                 machine {m} has {}",
                v.unwrap_or_default()
            )));
        }
        parsed.push(p);
    }
    if parsed[1] < parsed[0] && !force {
        return Err(conflict(format!(
            "machine {to} has Claude Code {}, older than {} on {from}: update it there, or \
             force the move",
            target.unwrap_or_default(),
            source.unwrap_or_default()
        )));
    }
    Ok(())
}

/// `POST /fleet/v1/sessions/{id}/move {"to": "<machine>|@remote|@local", "force": false}`
/// (`to` empty or left out: the machine placement picks by load)
/// (view): `202 {"move_id", "to"}` once the move is recorded and its source told; `409` saying
/// why when it can't be moved there. With `"check": true` only the check runs: `200` and the
/// move's record once it has ended (`done` when the move could go ahead, else `failed`, its
/// `findings` saying why); `409` when the target can't check
/// ([`crate::fleet::proto::server_capability::MOVE_CHECK`]).
pub(super) async fn request(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(session_id): Path<String>,
    body: Bytes,
) -> Result<Response, ApiError> {
    authorize(&state, &headers, Role::View)?;
    let req: MoveRequest = json_body(&body, r#"{"to": "mini-1" | "@remote" | "@local" | ""}"#)?;
    let (id, to) = start_move(&state, &session_id, &req.to, req.force, req.check, req.work)?;
    if req.check {
        // Held until the answer is built: a caller gone before then aborts it.
        let (rec, _guard) = state
            .wait_check(&id)
            .await
            .map_err(|e| ApiError::new(StatusCode::GATEWAY_TIMEOUT, e))?;
        return Ok(Json(rec).into_response());
    }
    Ok((
        StatusCode::ACCEPTED,
        Json(json!({ "move_id": id, "to": to })),
    )
        .into_response())
}

/// Record a move of `session_id` to `to` (a machine, `@remote` or `@local`) and send its first
/// command (the check, when the target can check, else the start on the source): the move's id
/// and the machine it goes to, else why it can't move there. `check_only` runs only the check
/// (refused when the target can't). For the view's route and the fleet MCP's `fleet_move`.
pub(crate) fn start_move(
    state: &Shared,
    session_id: &str,
    to: &str,
    force: bool,
    check_only: bool,
    work: Option<Work>,
) -> Result<(String, String), ApiError> {
    let req = MoveRequest {
        to: to.to_owned(),
        force,
        check: check_only,
        work,
    };
    let session_id = session_id.to_owned();
    let rec = {
        let now = Instant::now();
        let mut reg = state.registry();
        let row = reg
            .session_named(&session_id, now)
            .ok_or_else(|| super::no_holder(&reg, &session_id, now))?;
        let from = row.machine;
        let session = row.info;
        if session.read_only {
            return Err(conflict(crate::fleet::claude::read_only::REFUSES_MOVE));
        }
        // The move goes by its first id, whichever was asked for.
        let session_id = session.session_id.clone();
        let source = reg
            .report_of(&from)
            .cloned()
            .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such machine"))?;
        let repo = placement::session_repo(&source, &session).ok_or_else(|| {
            conflict(format!(
                "the session's folder is in no repo machine {from} knows, so it can't be moved"
            ))
        })?;
        // No machine named: the one placement picks by load, as for a new session. An
        // automated session goes to the user's own machine only when they name it.
        let named_to = Some(req.to.trim())
            .filter(|t| !t.is_empty())
            .or_else(|| reg.automated(&session_id).map(|_| super::fleet_mcp::REMOTE));
        let to = match placement::parse_target(named_to) {
            Target::Machine(m) => m.to_owned(),
            requested => {
                let profile = session.profile.clone();
                let movers = [&[capability::MOVE][..], &V2].concat();
                let allowed = |r: &crate::fleet::proto::MachineReport| {
                    r.machine != from
                        && profile
                            .as_deref()
                            .is_none_or(|p| r.profiles.iter().any(|x| x.id == p))
                };
                // As the machine reported it: the row views see has no board's `manages`.
                let is_light =
                    (source.sessions.iter()).any(|s| s.is(&session_id) && reg.is_light(s));
                let work = req.work.unwrap_or(if is_light {
                    Work::Light
                } else {
                    Work::ByProject
                });
                match reg.place_among(&repo, requested, work, &movers, now, &allowed) {
                    Ok(p) => p.machine,
                    Err(e) => {
                        let at = match requested {
                            Target::Location(l) => Some(l),
                            _ => None,
                        };
                        return Err(too_old_among(&reg, at, now, &allowed, e.into()));
                    }
                }
            }
        };
        if to == from {
            return Err(conflict(format!("the session is already on {to}")));
        }
        let target = reg.report_of(&to).cloned().ok_or_else(|| {
            ApiError::new(StatusCode::NOT_FOUND, format!("no machine named {to}"))
        })?;
        if !reg.is_online(&to, now) {
            return Err(conflict(format!("machine {to} is offline")));
        }
        for m in [&from, &to] {
            if !reg.has_capability(m, capability::MOVE) {
                return Err(conflict(format!(
                    "machine {m}'s agent can't move sessions (update pooltime there)"
                )));
            }
        }
        // A move is checked first, takes the whole work tree and sends the commits with git:
        // an agent that can't is too old, and there is no other way.
        let older = [&from, &to]
            .into_iter()
            .find(|m| !V2.iter().all(|c| reg.has_capability(m, c)))
            // Nor from a source that could send an old conversation of the session's instead of
            // the one it runs: it can't tell, so neither can anyone here.
            .or_else(|| Some(&from).filter(|m| !reg.has_capability(m, capability::MOVE_RESUMED)))
            .cloned();
        if let Some(p) = session.profile.as_deref() {
            if !target.profiles.iter().any(|x| x.id == p) {
                return Err(conflict(format!(
                    "machine {to} does not serve the session's profile {p}"
                )));
            }
        }
        check_versions(
            (&from, source.cc_version.as_deref()),
            (&to, target.cc_version.as_deref()),
            req.force,
        )?;
        let named = reg.repo_name(&to, &repo);
        let has_repo = named.is_some();
        let clone = reg.clone_for(&to, &repo);
        if named.is_none() {
            if clone.is_none() {
                return Err(conflict(format!(
                    "machine {to} has no copy of {repo}, and it can't be cloned there"
                )));
            }
            if !reg.has_capability(&to, capability::CLONE) {
                return Err(conflict(format!(
                    "machine {to} has no copy of {repo}, and its agent can't clone it"
                )));
            }
        }
        // The files go over SSH when both ends can and the target takes shells from the
        // source; otherwise (and whenever that fails) as the whole pack.
        let rsync = [&from, &to]
            .iter()
            .all(|m| reg.has_capability(m, capability::MOVE_RSYNC))
            && reg
                .ssh_allowed(
                    &to,
                    Some(&from),
                    &crate::fleet::ssh::machine_label(&from),
                    now,
                )
                .is_ok();
        let mut rec = MoveRecord::new(
            new_move_id(),
            session_id.clone(),
            from,
            to,
            req.force,
            session.name,
            session.profile,
            Some(named.unwrap_or(repo)),
            clone,
            SystemTime::now(),
        );
        rec.rsync = rsync;
        rec.tree = true;
        let tuned = session.model_info.and_then(|m| m.tuned);
        if let Some(t) = tuned.filter(|t| t.failed.is_none()) {
            if !reg.has_capability(&rec.to, capability::TUNE) {
                rec.findings.push(CheckFinding::note(
                    CheckKind::Agent,
                    format!(
                        "fleet_tune's choice for it ({}) ends with the move: {}'s pooltime is too \
                         old for it",
                        crate::fleet::claude::tune::words(t.model.as_deref(), t.effort.as_deref()),
                        rec.to
                    ),
                ));
            }
        }
        // The commits go with git. The routes trust allows are what the check probes (the
        // target fetching from the source, the source pushing into the target when it has the
        // repo); the way is what the check found, never trust alone.
        let label = crate::fleet::ssh::machine_label;
        rec.git = Some(GitRoutes {
            fetch: reg
                .ssh_allowed(&rec.from, Some(&rec.to), &label(&rec.to), now)
                .is_ok(),
            push: has_repo
                && reg
                    .ssh_allowed(&rec.to, Some(&rec.from), &label(&rec.from), now)
                    .is_ok(),
        });
        // Checked before the session is told anything, both sides.
        rec.check = true;
        rec.survey_source = true;
        rec.close_target = reg.has_capability(&rec.to, capability::MOVE_CLOSE);
        rec.state = MoveStep::Checking;
        rec.check_only = check_only;
        if let Some(m) = older {
            // Refused up front, nothing asked of anyone: a dry run hears it as its check's
            // finding, a move as the refusal.
            let why = newer_needed(&m);
            if !check_only {
                return Err(conflict(why));
            }
            rec.findings
                .push(CheckFinding::block(CheckKind::Agent, why));
            crate::fleet::server::moves::end_check_now(&mut rec);
        }
        rec
    };
    let (id, to) = (rec.id.clone(), rec.to.clone());
    state.begin_move(rec).map_err(conflict)?;
    Ok((id, to))
}

/// The capabilities both ends of a move need besides [`capability::MOVE`]: the check, the whole
/// work tree and the commits by git. Older agents moved without them; that way is gone.
const V2: [&str; 3] = [
    capability::MOVE_CHECK,
    capability::MOVE_TREE,
    capability::MOVE_GIT_SSH,
];

/// No machine could take a move (`err`): when online machines (at `at`, any location when
/// `None`) that `allowed` lets take it can move sessions but are too old for today's moves,
/// that says why, naming them; else `err`.
fn too_old_among(
    reg: &crate::fleet::server::registry::Registry,
    at: Option<crate::fleet::proto::MachineLocation>,
    now: std::time::Instant,
    allowed: &dyn Fn(&crate::fleet::proto::MachineReport) -> bool,
    err: ApiError,
) -> ApiError {
    let has =
        |r: &crate::fleet::proto::MachineReport, c: &str| r.capabilities.iter().any(|x| x == c);
    let older: Vec<&str> = reg
        .online_reports(now)
        .into_iter()
        .filter(|r| allowed(r))
        .filter(|r| at.is_none_or(|l| crate::fleet::proto::effective_location(r) == l))
        .filter(|r| has(r, capability::MOVE) && !V2.iter().all(|c| has(r, c)))
        .map(|r| r.machine.as_str())
        .collect();
    match older.as_slice() {
        [] => err,
        [one] => conflict(newer_needed(one)),
        [rest @ .., last] => conflict(format!(
            "{} and {last} need a newer pooltime (update the fleet)",
            rest.join(", ")
        )),
    }
}

/// What a move says of a machine whose agent is too old for it.
fn newer_needed(machine: &str) -> String {
    format!("{machine} needs a newer pooltime (update the fleet)")
}

fn record(state: &Shared, id: &str) -> Result<MoveRecord, ApiError> {
    let missing = || ApiError::new(StatusCode::NOT_FOUND, "no such move");
    if !valid_move_id(id) {
        return Err(missing());
    }
    state.moves().get(id).cloned().ok_or_else(missing)
}

/// `GET /fleet/v1/moves/{id}` (view): the move's record.
pub(super) async fn get(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<MoveRecord>, ApiError> {
    authorize(&state, &headers, Role::View)?;
    Ok(Json(record(&state, &id)?))
}

/// The owner's abort when the source was last heard from `unheard` ago (`None`: not since the
/// server started): one away over [`SOURCE_AWAY`] can't confirm, so the move ends at once.
fn abort_event(unheard: Option<std::time::Duration>) -> MoveEvent {
    if unheard.is_none_or(|d| d > SOURCE_AWAY) {
        MoveEvent::AbortSourceAway
    } else {
        MoveEvent::AbortRequested
    }
}

/// `POST /fleet/v1/moves/{id}/abort` (view): give the move up, the session staying on its
/// source. `409` once the move is committed (`already moved`) or over.
pub(super) async fn abort(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<MoveRecord>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    let rec = record(&state, &id)?;
    if let Some(why) = abort_refusal(&rec) {
        return Err(conflict(why));
    }
    let unheard = state.registry().unheard_for(&rec.from, Instant::now());
    let rec = state
        .move_event(&id, abort_event(unheard))
        .ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such move"))?;
    if let Some(why) = rec.committed().then(|| abort_refusal(&rec)).flatten() {
        // Committed in between.
        return Err(conflict(why));
    }
    tracing::info!(move_id = %id, view = %p.name, "fleet move: abort asked for");
    Ok(Json(rec))
}

/// `POST /fleet/v1/moves/{id}/cancel-check` (view): the one waiting for the move's check gave up
/// ([`MoveEvent::CallerGone`]): a move still checking is aborted (nothing was done anywhere), any
/// other is left as it is, decided under the store's lock so a check that ends at the same moment
/// can't be taken for one still running. The record as it then is: `aborted` when it was still
/// checking, else where the move is (a passed check's move goes on). An older server has no such
/// route (`404`), so a caller never aborts a started move by mistake.
pub(super) async fn cancel_check(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
) -> Result<Json<MoveRecord>, ApiError> {
    let p = authorize(&state, &headers, Role::View)?;
    record(&state, &id)?;
    let gone = || state.move_event(&id, MoveEvent::CallerGone);
    let mut rec = gone().ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such move"))?;
    if rec.state == MoveStep::Checking {
        // Held back (the store could not write it): once more.
        rec = gone().ok_or_else(|| ApiError::new(StatusCode::NOT_FOUND, "no such move"))?;
        if rec.state == MoveStep::Checking {
            return Err(ApiError::new(
                StatusCode::INTERNAL_SERVER_ERROR,
                "the fleet server could not record the abort; the move is still checking",
            ));
        }
    }
    tracing::info!(move_id = %id, view = %p.name, state = ?rec.state, "fleet move: its check's caller gave up");
    Ok(Json(rec))
}

/// The move `id` for its source machine's pack calls: only that machine, only before the pack
/// is in.
fn source_move(
    state: &Shared,
    headers: &HeaderMap,
    id: &str,
) -> Result<(MoveRecord, String), ApiError> {
    let p = authorize(state, headers, Role::Machine)?;
    let rec = record(state, id)?;
    if rec.from != p.name {
        return Err(ApiError::new(
            StatusCode::FORBIDDEN,
            "only the move's source machine uploads its pack",
        ));
    }
    if rec.committed() || rec.ended() || rec.state == crate::fleet::proto::MoveStep::Aborting {
        return Err(conflict("the move is over"));
    }
    Ok((rec, format!("{}:{}", p.role.as_str(), p.name)))
}

/// `POST /fleet/v1/moves/{id}/pack` (the move's source machine), an [`UploadRequest`]: start
/// the pack's upload for the move's target. Chunks and status go through `/fleet/v1/uploads`.
pub(super) async fn pack(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path(id): Path<String>,
    body: Bytes,
) -> Result<Json<UploadStatus>, ApiError> {
    let (rec, owner) = source_move(&state, &headers, &id)?;
    if rec.pack.is_some() {
        return Err(conflict("the move's pack is already uploaded"));
    }
    let req: UploadRequest = json_body(
        &body,
        r#"{"name": "pack.tar", "size": 1234, "sha256": "<hex>"}"#,
    )?;
    Ok(Json(uploads(&state)?.create_pack(
        &owner,
        &rec.id,
        &rec.to,
        &req,
        Instant::now(),
    )?))
}

/// `POST /fleet/v1/moves/{id}/pack/{upload_id}/finish` (the move's source machine): check the
/// pack whole (every chunk in, the hash right). It is then complete: the source reports
/// `uploaded` with it, and the target downloads it.
pub(super) async fn pack_finish(
    State(state): State<Shared>,
    headers: HeaderMap,
    Path((id, upload_id)): Path<(String, String)>,
) -> Result<Json<UploadStatus>, ApiError> {
    let (rec, owner) = source_move(&state, &headers, &id)?;
    let (move_id, _) = uploads(&state)?.pack_info(&owner, &upload_id, Instant::now())?;
    if move_id.as_deref() != Some(rec.id.as_str()) {
        return Err(ApiError::new(
            StatusCode::NOT_FOUND,
            "that upload is not this move's pack",
        ));
    }
    let st = state.clone();
    let (o, u) = (owner.clone(), upload_id.clone());
    tokio::task::spawn_blocking(move || {
        uploads(&st)?.check(&o, &u, Instant::now())?;
        Ok::<_, ApiError>(())
    })
    .await
    .map_err(|e| ApiError::new(StatusCode::INTERNAL_SERVER_ERROR, e.to_string()))??;
    Ok(Json(uploads(&state)?.status(
        &owner,
        &upload_id,
        Instant::now(),
    )?))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn an_abort_ends_at_once_when_the_source_is_away() {
        use std::time::Duration;
        let min = Duration::from_secs(60);
        assert_eq!(abort_event(Some(min)), MoveEvent::AbortRequested);
        assert_eq!(abort_event(Some(11 * min)), MoveEvent::AbortSourceAway);
        assert_eq!(abort_event(None), MoveEvent::AbortSourceAway);
    }

    #[test]
    fn versions_in_range_and_not_older() {
        let ok = |s, t, force| check_versions(("laptop", s), ("mini-1", t), force).map_err(|e| e.1);
        assert!(ok(Some("2.1.353"), Some("2.1.353"), false).is_ok());
        assert!(ok(Some("2.1.350"), Some("2.1.353 (Claude Code)"), false).is_ok());
        let older = ok(Some("2.1.353"), Some("2.1.350"), false).unwrap_err();
        assert!(older.contains("older than 2.1.353 on laptop"), "{older}");
        assert!(ok(Some("2.1.353"), Some("2.1.350"), true).is_ok());
        let out = ok(Some("2.1.353"), Some("2.2.0"), true).unwrap_err();
        assert!(out.contains("mini-1 has 2.2.0"), "{out}");
        assert!(ok(None, Some("2.1.353"), false)
            .unwrap_err()
            .contains("laptop's Claude Code version"));
    }
}
