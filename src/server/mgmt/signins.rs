//! Sign-in flows driven over the API: starting one, its status, a pasted code and binding the
//! result.

use std::collections::HashMap;
use std::sync::{Arc, Mutex, MutexGuard};

use axum::body::Body;
use axum::extract::{Path, State};
use axum::response::Response;
use http::HeaderMap;
use serde_json::{json, Value};
use time::OffsetDateTime;

use super::{
    bad, blocking, identity_json, internal, ok, parse_id, parse_provider, read_object,
    taken_message, ts, SIGNIN_RETENTION,
};
use crate::accounts::{AccountId, AccountMeta, Identity};
use crate::providers::anthropic::anthropic_error;
use crate::providers::ProviderId;
use crate::server::AppState;
use crate::signin::claude::ClaudeSignIn;
use crate::signin::openai::{ActiveSignIn, CallbackPortsBusy, OpenAiSignIn};
use crate::signin::{
    PendingSignIn, SignInFlow, SignInHandle, SignInMode, SignInResult, SubmitError,
};

/// The flows the API knows by id: a [`SignInHandle`] to drive each, and its result once known.
/// Entries are dropped [`SIGNIN_RETENTION`] after their expiry.
#[derive(Default)]
pub struct SignIns {
    inner: Arc<Mutex<HashMap<String, SignInEntry>>>,
    /// The pending ChatGPT sign-in, superseded by the next one.
    openai: ActiveSignIn,
}

pub(super) struct SignInEntry {
    account: AccountId,
    handle: SignInHandle,
    expires_at: OffsetDateTime,
    result: Option<SignInResult>,
}

pub(super) fn lock(
    m: &Mutex<HashMap<String, SignInEntry>>,
) -> MutexGuard<'_, HashMap<String, SignInEntry>> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

impl SignIns {
    /// Track `pending` and record its result when it ends. Needs a tokio runtime.
    fn register(&self, account: AccountId, pending: PendingSignIn, now: OffsetDateTime) {
        let id = pending.id.clone();
        {
            let mut map = lock(&self.inner);
            map.retain(|_, e| e.expires_at + SIGNIN_RETENTION > now);
            map.insert(
                id.clone(),
                SignInEntry {
                    account,
                    handle: pending.handle(),
                    expires_at: pending.expires_at,
                    result: None,
                },
            );
        }
        let inner = self.inner.clone();
        tokio::spawn(async move {
            let result = pending.wait().await;
            if let Some(e) = lock(&inner).get_mut(&id) {
                e.result = Some(result);
            }
        });
    }

    /// End every still-pending sign-in of `account` (a new one replaces them), so repeated
    /// starts never pile up callback listeners. Finished ones stay readable.
    pub(super) fn supersede_account(&self, account: &AccountId) {
        let pending: Vec<SignInHandle> = lock(&self.inner)
            .values()
            .filter(|e| &e.account == account && e.result.is_none())
            .map(|e| e.handle.clone())
            .collect();
        for h in pending {
            h.supersede();
        }
    }

    fn handle(&self, id: &str) -> Option<SignInHandle> {
        lock(&self.inner).get(id).map(|e| e.handle.clone())
    }

    fn set_result(&self, id: &str, result: SignInResult) {
        if let Some(e) = lock(&self.inner).get_mut(id) {
            e.result = Some(result);
        }
    }

    fn view(&self, id: &str) -> Option<Value> {
        let map = lock(&self.inner);
        let e = map.get(id)?;
        let mut out = json!({
            "signin_id": id,
            "account": e.account.as_str(),
            "expires_at": ts(e.expires_at),
        });
        let extra = match &e.result {
            None => json!({ "status": "pending" }),
            Some(SignInResult::Saved { identity }) => {
                json!({ "status": "saved", "identity": identity_json(identity) })
            }
            Some(SignInResult::NeedsBinding { got }) => {
                json!({ "status": "needs_binding", "got": identity_json(got) })
            }
            Some(SignInResult::Mismatch { expected, got }) => json!({
                "status": "mismatch",
                "expected": identity_json(expected),
                "got": identity_json(got),
                "message": mismatch_message(&e.account, expected, got),
            }),
            Some(SignInResult::Failed(message)) => {
                json!({ "status": "failed", "message": message })
            }
        };
        if let (Some(o), Value::Object(x)) = (out.as_object_mut(), extra) {
            o.extend(x);
        }
        Some(out)
    }
}

pub fn mismatch_message(account: &AccountId, expected: &Identity, got: &Identity) -> String {
    let who = |i: &Identity| {
        i.email
            .clone()
            .unwrap_or_else(|| "a different account".into())
    };
    format!(
        "signed in as {}, but account '{account}' belongs to {}: sign out of claude.ai and sign in as {} (nothing was saved)",
        who(got),
        who(expected),
        who(expected),
    )
}

/// Start a sign-in for `{id}`, creating the account first when it does not exist yet.
/// `{mode?: "callback"|"paste", provider?, hint?}`. Only Anthropic accounts can sign in so far.
pub(crate) async fn login(
    State(app): State<Arc<AppState>>,
    Path(raw): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let id = match parse_id(&raw) {
        Ok(id) => id,
        Err(r) => return r,
    };
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let mode = match body.get("mode").and_then(Value::as_str) {
        None | Some("callback") => SignInMode::Callback,
        Some("paste") => SignInMode::PasteCode,
        Some(_) => return bad("mode must be \"callback\" or \"paste\""),
    };
    let requested = match body.get("provider") {
        None => None,
        Some(v) => match v.as_str().map(parse_provider) {
            Some(Ok(p)) => Some(p),
            Some(Err(r)) => return r,
            None => return bad("provider must be a string"),
        },
    };
    let hint = body.get("hint").and_then(Value::as_str).map(str::to_owned);

    let (a, rid) = (app.clone(), id.clone());
    let found = blocking(move || (a.registry.get(&rid), a.registry.taken(&rid))).await;
    let existing = match found {
        Ok((None, true)) => {
            return anthropic_error(409, "invalid_request_error", &taken_message(&id))
        }
        Ok((m, _)) => m,
        Err(r) => return r,
    };
    let provider = match (&existing, requested) {
        (Some(m), Some(p)) if m.provider != p => {
            return bad(format!(
                "account '{id}' is a {} account, not {p}",
                m.provider
            ))
        }
        (Some(m), _) => m.provider,
        (None, p) => p.unwrap_or(ProviderId::Anthropic),
    };
    let created = existing.is_none();
    app.signins.supersede_account(&id);
    if created {
        let (a, rid) = (app.clone(), id.clone());
        let saved = blocking(move || a.registry.upsert(AccountMeta::new(rid, provider))).await;
        match saved {
            Ok(Ok(())) => app.state.notify_changed(),
            Ok(Err(e)) => {
                tracing::error!(account = %id, error = %format!("{e:#}"), "could not create account");
                return internal("could not create the account");
            }
            Err(r) => return r,
        }
    }
    let started = match provider {
        ProviderId::Anthropic => ClaudeSignIn::new(
            app.cfg.anthropic.clone(),
            app.registry.clone(),
            app.state.clone(),
            app.upstream.clone(),
        )
        .start(&id, hint.as_deref(), mode),
        // One pending ChatGPT sign-in at a time (fixed callback ports): a new one supersedes it.
        ProviderId::OpenAi => {
            OpenAiSignIn::new(
                app.cfg.openai.clone(),
                app.registry.clone(),
                app.state.clone(),
                app.upstream.clone(),
            )
            .with_active(app.signins.openai.clone())
            .start_superseding(&id, hint.as_deref(), mode)
            .await
        }
    };
    match started {
        Ok(pending) => {
            let out = json!({
                "signin_id": pending.id,
                "authorize_url": pending.authorize_url,
                "expires_at": ts(pending.expires_at),
            });
            tracing::info!(account = %id, signin = %pending.id, "sign-in started");
            app.signins.register(id, pending, OffsetDateTime::now_utc());
            ok(out)
        }
        Err(e) => {
            tracing::warn!(account = %id, error = %format!("{e:#}"), "could not start sign-in");
            if created {
                let (a, rid) = (app.clone(), id.clone());
                let _ = blocking(move || a.registry.remove(&rid)).await;
            }
            if let Some(busy) = e.downcast_ref::<CallbackPortsBusy>() {
                return anthropic_error(409, "invalid_request_error", &busy.to_string());
            }
            internal(&format!("could not start sign-in: {e:#}"))
        }
    }
}

pub(super) async fn signin_status(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    match app.signins.view(&id) {
        Some(v) => ok(v),
        None => anthropic_error(404, "not_found_error", "unknown or expired sign-in"),
    }
}

/// `{code}`: the pasted `code#state` line (or the redirect URL). Returns once the input is
/// accepted; the outcome shows on `GET /api/v1/signin/{id}`.
pub(super) async fn signin_code(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
    headers: HeaderMap,
    body: Body,
) -> Response {
    let body = match read_object(&headers, body).await {
        Ok(b) => b,
        Err(r) => return r,
    };
    let Some(handle) = app.signins.handle(&id) else {
        return anthropic_error(404, "not_found_error", "unknown or expired sign-in");
    };
    let Some(code) = body.get("code").and_then(Value::as_str) else {
        return bad("code is required (the <code>#<state> line from the sign-in page)");
    };
    match handle.submit_code(code) {
        Ok(()) => ok(json!({ "ok": true })),
        Err(e @ SubmitError::AlreadyUsed) => {
            anthropic_error(409, "invalid_request_error", &e.to_string())
        }
        Err(e) => bad(e.to_string()),
    }
}

/// Confirm a `needs_binding` sign-in: save the held credentials and record the identity.
pub(super) async fn signin_bind(
    State(app): State<Arc<AppState>>,
    Path(id): Path<String>,
) -> Response {
    let Some(handle) = app.signins.handle(&id) else {
        return anthropic_error(404, "not_found_error", "unknown or expired sign-in");
    };
    match handle.bind().await {
        Ok(identity) => {
            let out = json!({ "ok": true, "identity": identity_json(&identity) });
            app.signins
                .set_result(&id, SignInResult::Saved { identity });
            ok(out)
        }
        Err(e) => anthropic_error(409, "invalid_request_error", &format!("{e:#}")),
    }
}
