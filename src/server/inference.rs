//! `POST /v1/messages`: route resolution, the per-provider failover loop, the classifier plan
//! and cross-provider fallback (INV §1 exhaustion, §2, §5; port of bro `handleAnthropic` and
//! `proxyAnthropicMessages`' account loop).
//!
//! Flow: request id (set by the router's middleware) -> parse -> resolve route ->
//! * OpenAI route -> that provider only;
//! * classifier (`routing.classifier_route = "anthropic"`) -> Anthropic first, mapped fallback
//!   kept, session affinity never read or written, `X-Pool-Route: classifier`;
//! * unmapped Claude model -> Anthropic only;
//! * mapped family -> [`fallback::pick_provider`] then
//!   [`fallback::serve_with_cross_provider_fallback`].
//!
//! Per provider ([`serve_provider`]): loop { sticky pin if usable and in the active tier, else
//! `choose` -> reserve -> token -> `attempt` } until a response commits, an outcome is terminal,
//! or no account is left. Providers record success/errors themselves; this module only logs each
//! attempt (classified reason, never bodies or upstream text), evicts pins on quota/access
//! denials, and sets affinity on success.

use std::collections::HashSet;
use std::sync::Arc;
use std::time::Instant as StdInstant;

use axum::extract::{Request, State};
use axum::response::Response;
use http::{HeaderValue, StatusCode};
use serde_json::Value;
use time::OffsetDateTime;

use super::classifier;
use super::fallback::{self, ProviderPool, Served, Verdict};
use super::router::{read_json, BodyReadAborted};
use super::AppState;
use crate::accounts::{AccountId, AccountMeta, AccountStatus, RateLimitSnapshot, TokenUsage};
use crate::errors::{FailReason, TransportKind};
use crate::logging::new_request_id;
use crate::models::{effective_effort, family_of, Route};
use crate::providers::anthropic::{
    anthropic_error, network_unavailable_response, refresh_failure_outcome, POOL_ACCOUNT_HEADER,
};
use crate::providers::openai::derive_effort_tier;
use crate::providers::{AttemptCtx, AttemptOutcome, InboundRequest, ProviderId, TokenUsageFuture};
use crate::routing::reserve::WaitBudget;
use crate::routing::{choose, usable, Candidate, Tuning};
use crate::store::journal::{Journal, FAILOVER};
use crate::upstream::Limits;
use tracing::Instrument;

/// Response header carrying the inbound request id (every response).
pub const REQUEST_ID_HEADER: &str = "x-pooltime-request-id";
/// Response header marking a classifier-routed request.
pub const POOL_ROUTE_HEADER: &str = "x-pool-route";

/// The inbound request id, placed in the request extensions by the router middleware.
#[derive(Debug, Clone)]
pub struct RequestId(pub String);

/// Exhaustion message when no account exists at all (bro wording, pooltime command).
pub const NO_ACCOUNTS_MESSAGE: &str =
    "No Claude accounts configured. Add one with: pooltime accounts add <name>";
/// Exhaustion message when accounts exist but none could serve (bro wording verbatim).
pub const ALL_UNAVAILABLE_MESSAGE: &str =
    "All Claude accounts are currently unavailable (logged out or rate limited). Check the dashboard.";

/// `POST /v1/messages`.
pub async fn messages(State(app): State<Arc<AppState>>, req: Request) -> Response {
    let request_id = req
        .extensions()
        .get::<RequestId>()
        .map(|r| r.0.clone())
        .unwrap_or_else(new_request_id);
    // Created before the first `.await`: if the client goes away at any point, dropping this
    // handler drops the entry and it is written as `client_cancelled`.
    let journal = Journal::start(app.store.clone(), &request_id, OffsetDateTime::now_utc());
    journal.set_path(req.uri().path());
    if let Some(c) = req.extensions().get::<super::auth::FleetClient>() {
        journal.set_client(&c.0);
    }
    let span = tracing::info_span!("request", request_id = %request_id);
    let (parts, body) = req.into_parts();
    let (raw_body, json) = match read_json(&parts.headers, body).await {
        Ok(v) => v,
        Err(resp) => {
            // The body broke off mid-read: the client went away. Nothing is recorded, so the
            // entry is written as `client_cancelled` (no status: no response reached anyone).
            if resp.extensions().get::<BodyReadAborted>().is_some() {
                return resp;
            }
            journal.respond(
                resp.status().as_u16(),
                "error",
                Some("invalid_request".into()),
            );
            return resp;
        }
    };
    let model = json
        .get("model")
        .and_then(Value::as_str)
        .unwrap_or_default()
        .to_string();
    let stream = json.get("stream").and_then(Value::as_bool).unwrap_or(false);
    let session_user_id = json
        .pointer("/metadata/user_id")
        .and_then(Value::as_str)
        .filter(|s| !s.is_empty())
        .map(str::to_string);
    journal.set_model(&model);
    if let Some(u) = &session_user_id {
        journal.set_session(u);
    }
    // Usage attribution: the working directory the body names, recorded as a hash. Its project
    // is resolved in the background (never on this request's path).
    if let Some(cwd) = crate::analytics::attribution::working_dir(&json) {
        let ts = OffsetDateTime::now_utc().unix_timestamp();
        if let Some(h) = app.projects.observe(&app.store, cwd, ts) {
            journal.set_cwd_hash(h);
        }
    }
    let req = InboundRequest {
        raw_body,
        json,
        headers: parts.headers,
        model,
        stream,
        session_user_id,
        affinity: true,
        request_id,
        journal,
    };
    handle(&app, req).instrument(span).await
}

/// Serve `req` and record the response on its journal entry.
async fn handle(app: &Arc<AppState>, req: InboundRequest) -> Response {
    let journal = req.journal.clone();
    let served = route_and_serve(app, req).await;
    let (outcome, reason) = match served.verdict {
        Verdict::Served => ("completed", None),
        Verdict::Failed(r) => ("error", Some(r.detail())),
        Verdict::NoAccount => ("error", Some("no_account".to_string())),
    };
    journal.set_served_provider(served.provider.as_str());
    journal.respond(served.response.status().as_u16(), outcome, reason);
    served.response
}

/// The route for `model` and, when its family is mapped, the mapped OpenAI route (efforts from
/// the request `json`).
pub(super) fn resolve_routes(app: &AppState, model: &str, json: &Value) -> (Route, Option<Route>) {
    let table = app.models.read().unwrap_or_else(|e| e.into_inner());
    let tier = derive_effort_tier(json);
    let mut route = table.resolve(model);
    if route.def.provider == ProviderId::OpenAi {
        route.effort = effective_effort(&route.def, None, tier);
    }
    // A mapping row's effort overrides replace the target route's own map (bro parity).
    let mapped = table.mapped_route(model).map(|mut m| {
        let row = family_of(model).and_then(|f| table.mapping_for(f));
        m.effort = effective_effort(&m.def, row, tier);
        m
    });
    (route, mapped)
}

async fn route_and_serve(app: &Arc<AppState>, mut req: InboundRequest) -> Served {
    let (route, mapped) = resolve_routes(app, &req.model, &req.json);
    // One slot-wait budget for the whole request, across retries and providers.
    let budget = WaitBudget::new(app.cfg.timeouts.inflight_wait);
    req.journal.set_provider(route.def.provider.as_str());

    if route.def.provider == ProviderId::OpenAi {
        return serve_provider(app, ProviderId::OpenAi, &route, &req, &budget, Op::Messages).await;
    }

    let cr = app.cfg.routing.classifier_route;
    app.drift.note(
        cr,
        &req.json,
        &req.model,
        &req.request_id,
        StdInstant::now(),
    );
    let is_classifier = classifier::bypasses_mapping(cr, &req.json);
    let (first, use_fallback, affinity) = if is_classifier {
        (Some(ProviderId::Anthropic), mapped.is_some(), false)
    } else if mapped.is_none() {
        (Some(ProviderId::Anthropic), false, true)
    } else {
        (choose_mapped_provider(app, &req).await, true, true)
    };
    req.affinity = affinity;
    let req = &req;

    let route_for = |svc: ProviderId| match (svc, mapped.as_ref()) {
        (ProviderId::OpenAi, Some(m)) => m,
        _ => &route,
    };
    let mut served = match first {
        // Neither provider has a usable account: let the Anthropic path produce its 503.
        None => {
            serve_provider(
                app,
                ProviderId::Anthropic,
                &route,
                req,
                &budget,
                Op::Messages,
            )
            .await
        }
        Some(first) if use_fallback => {
            fallback::serve_with_cross_provider_fallback(first, &req.request_id, |svc| {
                serve_provider(app, svc, route_for(svc), req, &budget, Op::Messages)
            })
            .await
        }
        Some(first) => {
            serve_provider(app, first, route_for(first), req, &budget, Op::Messages).await
        }
    };
    if is_classifier {
        served
            .response
            .headers_mut()
            .insert(POOL_ROUTE_HEADER, HeaderValue::from_static("classifier"));
    }
    served
}

/// View of one account at a point in time. `creds_ok` comes from the per-pass registry read;
/// the state fields are re-read live by [`live_view`] on every pick.
/// The routing preview builds the same view (or one from fixture data) and runs the same picks.
pub(super) struct Acct {
    pub(super) meta: AccountMeta,
    pub(super) creds_ok: bool,
    pub(super) status: AccountStatus,
    pub(super) spent: Vec<String>,
    pub(super) snapshot: Option<RateLimitSnapshot>,
    pub(super) active: u32,
}

/// Current state of `meta` from the StateBook and Sessions (cheap, in-memory; safe to call from
/// a `Reservations::reserve` pick closure). Read-only.
fn live_view(app: &AppState, meta: &AccountMeta, creds_ok: bool, now: OffsetDateTime) -> Acct {
    Acct {
        meta: meta.clone(),
        creds_ok,
        status: app.state.status(&meta.id, creds_ok, now),
        spent: app.state.spent_families(&meta.id, now),
        snapshot: app.state.state(&meta.id, now).snapshot,
        active: app.sessions.active_count(&meta.id, now),
    }
}

/// Every registered account (all providers) with its state at `now`. The registry and
/// credential files are read off the async runtime. Read-only.
pub(super) async fn load_accounts(app: &Arc<AppState>, now: OffsetDateTime) -> Vec<Acct> {
    let app = app.clone();
    let job = tokio::task::spawn_blocking(move || {
        app.registry
            .list()
            .into_iter()
            .map(|meta| {
                let creds_ok = matches!(app.registry.read_creds(&meta.id), Ok(Some(_)));
                live_view(&app, &meta, creds_ok, now)
            })
            .collect()
    });
    match job.await {
        Ok(v) => v,
        Err(e) => {
            tracing::warn!(error = %e, "account snapshot task failed");
            Vec::new()
        }
    }
}

pub(super) fn candidate(a: &Acct) -> Candidate<'_> {
    Candidate {
        meta: &a.meta,
        snapshot: a.snapshot.as_ref(),
        active_sessions: a.active,
    }
}

/// Pick within one provider's usable `cands`: a sticky `pinned` account wins while it is among
/// the candidates (usable, not tried, has room) **and** in the active (lowest priority number)
/// tier; otherwise [`choose`].
pub fn pick_account<'a>(
    cands: &[Candidate<'a>],
    pinned: Option<&AccountId>,
    tuning: &Tuning,
    cursor: &std::sync::atomic::AtomicUsize,
    now: OffsetDateTime,
    family: Option<&str>,
) -> Option<&'a AccountId> {
    if let Some(pin) = pinned {
        let min = cands.iter().map(|c| c.meta.priority).min()?;
        if let Some(c) = cands
            .iter()
            .find(|c| &c.meta.id == pin && c.meta.priority == min)
        {
            let meta: &'a AccountMeta = c.meta;
            return Some(&meta.id);
        }
    }
    choose(cands, tuning, cursor, now, family)
}

/// One pick on provider `pid` among `live` (already narrowed to accounts with room): the
/// [`usable`] filter, then [`pick_account`]. `serve_provider`'s reserve closure and the routing
/// preview both pick through this.
#[allow(clippy::too_many_arguments)]
pub(super) fn pick_among<'a>(
    live: impl IntoIterator<Item = &'a Acct>,
    pid: ProviderId,
    family: Option<&str>,
    tried: &HashSet<AccountId>,
    pin: Option<&AccountId>,
    tuning: &Tuning,
    cursor: &std::sync::atomic::AtomicUsize,
    now: OffsetDateTime,
) -> Option<AccountId> {
    let cands = candidates(live, pid, family, tried);
    pick_account(&cands, pin, tuning, cursor, now, family).cloned()
}

/// The [`usable`] accounts of `live` for provider `pid` / `family`, as scoring candidates.
pub(super) fn candidates<'a>(
    live: impl IntoIterator<Item = &'a Acct>,
    pid: ProviderId,
    family: Option<&str>,
    tried: &HashSet<AccountId>,
) -> Vec<Candidate<'a>> {
    live.into_iter()
        .filter(|a| usable(&a.meta, &a.status, pid, family, &a.spent, tried))
        .map(candidate)
        .collect()
}

/// What a mapped-provider decision reads besides the accounts.
pub(super) struct ProviderEnv<'a> {
    /// Providers with a registered implementation.
    pub(super) registered: &'a dyn Fn(ProviderId) -> bool,
    /// Whether `account` of `provider` is under its in-flight cap.
    pub(super) has_room: &'a dyn Fn(ProviderId, &AccountId) -> bool,
    pub(super) tuning: &'a Tuning,
    pub(super) cursor: &'a std::sync::atomic::AtomicUsize,
    pub(super) now: OffsetDateTime,
}

/// The provider decision for a mapped request over `accts` (bro `chooseMappedService`):
/// Anthropic listed first so exact ties keep Claude primary; capacity is a preference, so a
/// second pass ignores in-flight caps. Pure over its inputs (the cursor is only read).
pub(super) fn mapped_provider(
    accts: &[Acct],
    model: &str,
    pins: &[(ProviderId, AccountId)],
    most_recent: Option<ProviderId>,
    env: &ProviderEnv<'_>,
) -> Option<fallback::ProviderPick> {
    let order = [ProviderId::Anthropic, ProviderId::OpenAi];
    let no_tried = HashSet::new();
    for respect_cap in [true, false] {
        let pools: Vec<ProviderPool<'_>> = order
            .iter()
            .filter(|p| (env.registered)(**p))
            .map(|&p| {
                let family = family_for(p, model);
                let cands = accts
                    .iter()
                    .filter(|a| usable(&a.meta, &a.status, p, family, &a.spent, &no_tried))
                    .filter(|a| !respect_cap || (env.has_room)(p, &a.meta.id))
                    .map(candidate)
                    .collect();
                ProviderPool {
                    provider: p,
                    family,
                    cands,
                }
            })
            .collect();
        if let Some(p) = fallback::pick_provider_explained(
            &pools,
            pins,
            most_recent,
            env.tuning,
            env.cursor,
            env.now,
        ) {
            return Some(p);
        }
    }
    None
}

pub(super) fn family_for(provider: ProviderId, model: &str) -> Option<&'static str> {
    match provider {
        ProviderId::Anthropic => family_of(model),
        // Codex accounts have no per-family windows.
        ProviderId::OpenAi => None,
    }
}

pub(super) fn cap_for(app: &AppState, provider: ProviderId) -> u32 {
    match provider {
        ProviderId::Anthropic => app.cfg.routing.anthropic_max_inflight,
        ProviderId::OpenAi => app.cfg.routing.codex_max_inflight,
    }
}

/// Whether `id` of `provider` is under the provider's in-flight cap now.
pub(super) fn has_room(app: &AppState, provider: ProviderId, id: &AccountId) -> bool {
    let cap = cap_for(app, provider);
    cap == 0 || app.reservations.in_flight(id) < cap
}

/// Provider for a mapped request ([`mapped_provider`] over the live state).
async fn choose_mapped_provider(app: &Arc<AppState>, req: &InboundRequest) -> Option<ProviderId> {
    let now = OffsetDateTime::now_utc();
    let accts = load_accounts(app, now).await;
    let tuning = app.tuning();
    let user = req.session_user_id.as_deref();
    let pins: Vec<(ProviderId, AccountId)> = user
        .map(|u| {
            [ProviderId::Anthropic, ProviderId::OpenAi]
                .iter()
                .filter_map(|p| app.sessions.pinned(*p, u, now).map(|a| (*p, a)))
                .collect()
        })
        .unwrap_or_default();
    let most_recent = user.and_then(|u| app.sessions.last_provider(u));
    let env = ProviderEnv {
        registered: &|p| app.providers.contains_key(&p),
        has_room: &|p, id| has_room(app, p, id),
        tuning: &tuning,
        cursor: &app.cursor,
        now,
    };
    mapped_provider(&accts, &req.model, &pins, most_recent, &env).map(|p| p.provider)
}

/// Put the served attempt's token usage on the journal entry: at once when known (buffered
/// responses), else from a small task that holds the entry until the stream resolves the usage
/// (or drops it on abort), so the row is written with it.
///
/// Codex counts cached tokens in its input, Anthropic beside it; the journal keeps Anthropic's
/// way for both, so that its four counts add up to what was used.
fn record_usage(journal: &Journal, pid: ProviderId, usage: Option<TokenUsageFuture>) {
    let Some(mut rx) = usage else { return };
    let apart = move |mut u: TokenUsage| {
        if pid == ProviderId::OpenAi {
            u.input_tokens = u.input_tokens.saturating_sub(u.cache_read);
        }
        u
    };
    match rx.try_recv() {
        Ok(u) => journal.tokens(apart(u)),
        Err(tokio::sync::oneshot::error::TryRecvError::Closed) => {}
        Err(tokio::sync::oneshot::error::TryRecvError::Empty) => {
            let journal = journal.clone();
            tokio::spawn(async move {
                if let Ok(u) = rx.await {
                    journal.tokens(apart(u));
                }
            });
        }
    }
}

fn set_account_header(resp: &mut Response, acct: &AccountId) {
    if let Ok(v) = HeaderValue::from_str(acct.as_str()) {
        resp.headers_mut().insert(POOL_ACCOUNT_HEADER, v);
    }
}

/// What [`serve_provider`] asks of the chosen account.
#[derive(Debug, Clone, Copy, PartialEq, Eq)]
pub(super) enum Op {
    /// `POST /v1/messages`.
    Messages,
    /// `POST /v1/messages/count_tokens`: same account choice and failover, not an inference.
    CountTokens,
}

/// An answer Claude Code waits for or tries again: a limit, or a failure of the upstream.
fn worth_waiting_for(r: &Response) -> bool {
    r.status() == StatusCode::TOO_MANY_REQUESTS || r.status().is_server_error()
}

/// The answer the client gets when no account served: the last one, except that an account whose
/// refresh was refused gives way to `passing`, the latest answer before it that is worth waiting
/// for. Claude Code takes the 401 as its own sign-in having ended and stops, though an account
/// tried before only waits for its limit. The refusal is still in the log, in the journal's
/// attempts and in the account's state.
fn best_answer(
    last: Option<(FailReason, Response)>,
    passing: Option<(FailReason, Response)>,
) -> Option<(FailReason, Response)> {
    match &last {
        Some((FailReason::Refresh(_), r)) if !worth_waiting_for(r) => passing.or(last),
        _ => last,
    }
}

/// Whether an account of provider `pid` not in `tried` only waits for its limit: its own, or that
/// of the model `family` asked for.
async fn limited_elsewhere(
    app: &Arc<AppState>,
    pid: ProviderId,
    family: Option<&str>,
    tried: &HashSet<AccountId>,
) -> bool {
    let accts = load_accounts(app, OffsetDateTime::now_utc()).await;
    accts
        .iter()
        .filter(|a| a.meta.provider == pid && !tried.contains(&a.meta.id))
        .any(|a| match a.status {
            AccountStatus::RateLimited { .. } => true,
            AccountStatus::Ready => family.is_some_and(|f| a.spent.iter().any(|s| s == f)),
            _ => false,
        })
}

/// Serve `req` on one provider, failing over across its accounts.
pub(super) async fn serve_provider(
    app: &Arc<AppState>,
    pid: ProviderId,
    route: &Route,
    req: &InboundRequest,
    budget: &WaitBudget,
    op: Op,
) -> Served {
    let rid = req.request_id.as_str();
    let Some(provider) = app.providers.get(&pid) else {
        tracing::warn!(request_id = rid, provider = %pid, "no provider registered for route");
        return Served {
            response: anthropic_error(
                503,
                "api_error",
                &format!("pooltime: no {pid} provider is available to serve this request"),
            ),
            verdict: Verdict::NoAccount,
            provider: pid,
        };
    };
    let family = family_for(pid, &req.model);
    let user = if req.affinity {
        req.session_user_id.as_deref()
    } else {
        None
    };
    let tuning = app.tuning();
    let idle = match pid {
        ProviderId::Anthropic => app.cfg.timeouts.anthropic_idle,
        ProviderId::OpenAi => app.cfg.timeouts.codex_idle,
    };
    // The provider's API host failed its DNS lookup moments ago: every account here sends to it,
    // so none is tried (another provider, another host, may still serve a mapped request).
    if let Some(host) = provider
        .api_host()
        .filter(|h| app.upstream.dns().is_down(h))
    {
        tracing::info!(request_id = rid, provider = %pid, host, "API host does not resolve; provider skipped");
        return Served {
            response: network_unavailable_response(),
            verdict: Verdict::Failed(FailReason::Network(TransportKind::Dns)),
            provider: pid,
        };
    }
    let mut tried: HashSet<AccountId> = HashSet::new();
    // The last account's answer, and the latest before it that is worth waiting for (a limit, a
    // 5xx): a refused refresh never hides that one (see `best_answer`).
    let mut last: Option<(FailReason, Response)> = None;
    let mut passing: Option<(FailReason, Response)> = None;
    let mut total_accounts;

    loop {
        let now = OffsetDateTime::now_utc();
        let accts = load_accounts(app, now).await;
        total_accounts = accts.len();
        // Registry metadata and credential presence come from this pass; account state, load
        // and the session pin are re-read live on every pick, because `reserve` may re-pick
        // many times while it waits for a slot (a bench or an expired cooldown must count).
        let pick = |has_room: &dyn Fn(&AccountId) -> bool| {
            let now = OffsetDateTime::now_utc();
            let live: Vec<Acct> = accts
                .iter()
                .filter(|a| a.meta.provider == pid && !tried.contains(&a.meta.id))
                .filter(|a| has_room(&a.meta.id))
                .map(|a| live_view(app, &a.meta, a.creds_ok, now))
                .collect();
            let pin = user.and_then(|u| app.sessions.pinned(pid, u, now));
            pick_among(
                &live,
                pid,
                family,
                &tried,
                pin.as_ref(),
                &tuning,
                &app.cursor,
                now,
            )
        };
        let Some(reservation) = app.reservations.reserve(pick, pid, budget).await else {
            break;
        };
        let acct_id = reservation.account().clone();
        let Some(meta) = accts.iter().find(|a| a.meta.id == acct_id).map(|a| &a.meta) else {
            // Unreachable: `pick` only returns ids from `accts`.
            tried.insert(acct_id);
            continue;
        };
        let journal = &req.journal;
        journal.begin_attempt(acct_id.as_str(), pid.as_str());
        let outcome = match provider.access_token(meta, false).await {
            Ok(token) => {
                let limits = Limits {
                    header_wait: idle,
                    idle,
                    // Caps the streamed body too, so it is the whole-request timeout.
                    deadline: tokio::time::Instant::now() + app.cfg.timeouts.request_timeout,
                };
                let ctx = AttemptCtx {
                    account: meta,
                    token,
                    route,
                    limits,
                    upstream: &app.upstream,
                    reservation: Some(reservation),
                };
                match op {
                    Op::Messages => provider.attempt(ctx, req, &app.state).await,
                    Op::CountTokens => provider.count_tokens(ctx, req, &app.state).await,
                }
            }
            Err(kind) => {
                drop(reservation);
                refresh_failure_outcome(kind)
            }
        };
        match outcome {
            AttemptOutcome::Done(mut resp, usage) => {
                journal.end_attempt("completed", None);
                record_usage(journal, pid, usage);
                tracing::info!(
                    request_id = rid,
                    account = %acct_id,
                    provider = %pid,
                    outcome = "done",
                    status = resp.status().as_u16(),
                    "attempt served"
                );
                if let Some(u) = user {
                    app.sessions
                        .set(pid, u, &acct_id, OffsetDateTime::now_utc());
                }
                set_account_header(&mut resp, &acct_id);
                return Served {
                    response: resp,
                    verdict: Verdict::Served,
                    provider: pid,
                };
            }
            AttemptOutcome::Terminal(mut resp, reason) => {
                journal.end_attempt("error", Some(reason.detail()));
                tracing::warn!(
                    request_id = rid,
                    account = %acct_id,
                    provider = %pid,
                    outcome = "terminal",
                    reason = %reason.detail(),
                    status = resp.status().as_u16(),
                    "attempt failed"
                );
                set_account_header(&mut resp, &acct_id);
                return Served {
                    response: resp,
                    verdict: Verdict::Failed(reason),
                    provider: pid,
                };
            }
            AttemptOutcome::Retry {
                reason,
                fallback_response,
            } => {
                journal.end_attempt(FAILOVER, Some(reason.detail()));
                if reason.is_dns() {
                    // Not the account's fault (nothing recorded); the host's outage is logged
                    // once by the DNS watch.
                    tracing::info!(
                        request_id = rid,
                        account = %acct_id,
                        provider = %pid,
                        outcome = "retry",
                        reason = %reason.detail(),
                        "attempt failed: host did not resolve"
                    );
                } else {
                    tracing::warn!(
                        request_id = rid,
                        account = %acct_id,
                        provider = %pid,
                        outcome = "retry",
                        reason = %reason.detail(),
                        "attempt failed; trying another account"
                    );
                }
                if matches!(
                    reason,
                    FailReason::Quota { .. } | FailReason::AccessDenied | FailReason::Billing
                ) {
                    app.sessions.evict_account(&acct_id);
                }
                tried.insert(acct_id);
                let api_host_down = matches!(reason, FailReason::Network(_));
                if let Some(before) = last.replace((reason, fallback_response)) {
                    if worth_waiting_for(&before.1) {
                        passing = Some(before);
                    }
                }
                if api_host_down {
                    // Every other account of this provider sends to the same API host.
                    break;
                }
            }
        }
    }

    tracing::warn!(
        request_id = rid,
        provider = %pid,
        tried = tried.len(),
        last_reason = %last.as_ref().map_or_else(|| "no_account".into(), |(r, _)| r.detail()),
        "no account left to serve the request"
    );
    let mut answer = best_answer(last, passing);
    // Still the refused refresh, while an account benched before this request only waits for its
    // limit: answer now what the next request gets, which finds no usable account.
    if let Some((FailReason::Refresh(_), r)) = &answer {
        if !worth_waiting_for(r) && limited_elsewhere(app, pid, family, &tried).await {
            answer = None;
        }
    }
    match answer {
        Some((reason, response)) => Served {
            response,
            verdict: Verdict::Failed(reason),
            provider: pid,
        },
        None => Served {
            response: anthropic_error(
                503,
                "overloaded_error",
                if total_accounts == 0 {
                    NO_ACCOUNTS_MESSAGE
                } else {
                    ALL_UNAVAILABLE_MESSAGE
                },
            ),
            verdict: Verdict::NoAccount,
            provider: pid,
        },
    }
}
