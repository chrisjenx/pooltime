//! Single-flight OAuth refresh shared by the providers (docs/spikes.md S1/S2, Ruling T15). Each
//! provider supplies a [`TokenEndpoint`] (request shape, failure classification, token parsing,
//! log label); everything else lives here.
//!
//! Exclusion layers, outermost first: one shared in-flight task per (account, force) (callers in
//! this process share one refresh), a per-account async mutex serialising forced/unforced tasks,
//! then the per-account `flock` (other pooltime processes), the last two held across the token HTTP
//! call. After each layer is acquired the credentials are re-read, because whoever held it may have
//! refreshed (refresh tokens rotate, so spending the old one again would kill the account).
//!
//! Cancellation safety: the critical section (flock, re-read, POST, persist, state updates) runs in
//! a `tokio::spawn`ed task owning its inputs. Callers only await its result, so a dropped caller
//! (client disconnect, wrapping timeout) can never lose a rotated refresh token.
//!
//! Nothing here logs or persists a token or an upstream message: only the classified
//! [`RefreshErrorKind`], the account and the upstream request id.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::Duration;

use futures_util::future::{BoxFuture, FutureExt, Shared};
use time::OffsetDateTime;
use tokio::time::Instant;

use crate::accounts::{AccountId, AccountMeta, Credentials, ErrorRecord, Registry, StateBook};
use crate::errors::{FailReason, RefreshErrorKind};
use crate::fsutil::FileLock;
use crate::upstream::{Limits, Upstream};

pub(crate) type RefreshResult = Result<String, RefreshErrorKind>;
/// A refresh running (or just finished) in a spawned task, awaitable by any number of callers.
type InFlight = Shared<BoxFuture<'static, RefreshResult>>;
/// Keyed by (account, force): a forced caller must not be satisfied by an unforced run.
type InFlightMap = Arc<Mutex<HashMap<(AccountId, bool), InFlight>>>;
type Gate = Arc<tokio::sync::Mutex<()>>;

/// The provider-specific half of a refresh.
pub(crate) trait TokenEndpoint: Send + Sync + 'static {
    /// Prefix of every log message (`"oauth refresh"` → `"oauth refresh failed"`).
    const LABEL: &'static str;
    /// The refresh-grant POST for `cur`, spending `refresh_token`.
    fn build_request(
        &self,
        cur: &Credentials,
        refresh_token: &str,
    ) -> Result<reqwest::Request, RefreshErrorKind>;
    /// The upstream request id of a token response.
    fn request_id(headers: &http::HeaderMap) -> Option<String>;
    /// Classify a non-2xx token response.
    fn classify_failure(status: u16, body: &str) -> RefreshErrorKind;
    /// Account-state side effects of a classified non-2xx response (dead marker, billing).
    fn on_rejected(state: &StateBook, id: &AccountId, old_rt: &str, kind: RefreshErrorKind);
    /// The new access token and the credentials to persist, from a 2xx `body`; `None` when the
    /// body carries no usable access token.
    fn next_credentials(
        id: &AccountId,
        cur: Credentials,
        old_rt: &str,
        body: &str,
        now: OffsetDateTime,
    ) -> Option<(String, Credentials)>;
}

/// What a refresh borrows from its provider.
pub(crate) struct Env<'a> {
    pub reg: &'a Arc<Registry>,
    pub state: &'a Arc<StateBook>,
    pub up: &'a Arc<Upstream>,
    /// Refresh an access token this long before it expires.
    pub skew: time::Duration,
    /// Bound for one token-endpoint call.
    pub timeout: Duration,
}

/// One provider's refresh bookkeeping: the per-account gates and the in-flight tasks.
#[derive(Default)]
pub(crate) struct RefreshHub {
    /// Serialises refresh tasks of one account within this process.
    gates: Mutex<HashMap<AccountId, Gate>>,
    /// Shared spawned refresh task per (account, force).
    inflight: InFlightMap,
}

/// Everything the spawned refresh task needs, owned.
struct Ctx<E> {
    endpoint: E,
    reg: Arc<Registry>,
    state: Arc<StateBook>,
    up: Arc<Upstream>,
    skew: time::Duration,
    timeout: Duration,
}

/// Removes the in-flight entry when the task ends, even by panic.
struct Cleanup {
    map: InFlightMap,
    key: (AccountId, bool),
}

impl Drop for Cleanup {
    fn drop(&mut self) {
        self.map
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .remove(&self.key);
    }
}

impl RefreshHub {
    /// A usable access token for `acct`, refreshing when `force` or when it expires within the
    /// skew. A token without an expiry counts as fresh; an account without a refresh token returns
    /// its stored token unless `force`. `refresh_expires_at` is never consulted: only the OAuth
    /// endpoint can declare a refresh token dead. A refresh token already known dead is not
    /// re-POSTed (`InvalidGrant` straight away). `endpoint` is called only when a refresh starts.
    ///
    /// Cancel-safe: dropping the returned future never loses an in-progress refresh.
    pub(crate) async fn access_token<E: TokenEndpoint>(
        &self,
        env: Env<'_>,
        acct: &AccountMeta,
        force: bool,
        endpoint: impl FnOnce() -> E,
    ) -> RefreshResult {
        let id = &acct.id;
        let creds = load(E::LABEL, env.reg, env.state, id)?;
        if let Some(r) = settled(E::LABEL, env.state, env.skew, id, &creds, force, None) {
            return r;
        }
        // Refreshing early (inside the skew): if the token host does not resolve, the current
        // token still works until it actually expires, so the request is not failed for it.
        let (current, expires_at) = (creds.access_token.clone(), creds.expires_at);
        let still_valid = || !force && expires_at.is_some_and(|e| e > OffsetDateTime::now_utc());
        match self
            .in_flight(env, id, force, creds.access_token, endpoint)
            .await
        {
            Err(k) if k.is_dns() && still_valid() => {
                tracing::debug!(account = %id, "token host did not resolve: using the still-valid token");
                Ok(current)
            }
            r => r,
        }
    }

    /// The shared refresh task for `(id, force)`, starting it if none is running.
    fn in_flight<E: TokenEndpoint>(
        &self,
        env: Env<'_>,
        id: &AccountId,
        force: bool,
        seen: String,
        endpoint: impl FnOnce() -> E,
    ) -> InFlight {
        let key = (id.clone(), force);
        let mut map = self.inflight.lock().unwrap_or_else(|e| e.into_inner());
        if let Some(f) = map.get(&key) {
            return f.clone();
        }
        let ctx = Ctx {
            endpoint: endpoint(),
            reg: env.reg.clone(),
            state: env.state.clone(),
            up: env.up.clone(),
            skew: env.skew,
            timeout: env.timeout,
        };
        let gate = self.gate(id);
        let cleanup = Cleanup {
            map: self.inflight.clone(),
            key: key.clone(),
        };
        let id = id.clone();
        // Spawned while holding the map lock: the task's `Cleanup` cannot run before the entry
        // below exists.
        let handle = tokio::spawn(async move {
            let _cleanup = cleanup;
            ctx.run(&id, force, &seen, gate).await
        });
        let fut: InFlight = async move { handle.await.unwrap_or(Err(RefreshErrorKind::Other)) }
            .boxed()
            .shared();
        map.insert(key, fut.clone());
        fut
    }

    /// Wait for the refreshes running now (shutdown: a rotated refresh token must reach disk).
    pub(crate) async fn drain(&self) {
        let running: Vec<InFlight> = self
            .inflight
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .values()
            .cloned()
            .collect();
        futures_util::future::join_all(running).await;
    }

    fn gate(&self, id: &AccountId) -> Gate {
        let mut m = self.gates.lock().unwrap_or_else(|e| e.into_inner());
        m.entry(id.clone()).or_default().clone()
    }

    /// No refresh task is registered.
    #[cfg(test)]
    pub(crate) fn is_idle(&self) -> bool {
        self.inflight.lock().unwrap().is_empty()
    }
}

/// `Some(result)` when no refresh is needed (or possible) for `creds`.
fn settled(
    label: &str,
    state: &StateBook,
    skew: time::Duration,
    id: &AccountId,
    creds: &Credentials,
    force: bool,
    seen: Option<&str>,
) -> Option<RefreshResult> {
    let now = OffsetDateTime::now_utc();
    let fresh = creds.expires_at.is_none_or(|e| e - now > skew);
    // A forced refresh is satisfied by another caller's refresh (token changed since we looked).
    let satisfied = !force || seen.is_some_and(|s| s != creds.access_token);
    if fresh && satisfied {
        return Some(Ok(creds.access_token.clone()));
    }
    if creds.refresh_token.is_none() {
        return Some(if force {
            Err(fail(label, state, id, RefreshErrorKind::Other, None))
        } else {
            Ok(creds.access_token.clone())
        });
    }
    None
}

fn load(
    label: &str,
    reg: &Registry,
    state: &StateBook,
    id: &AccountId,
) -> Result<Credentials, RefreshErrorKind> {
    match reg.read_creds(id) {
        Ok(Some(c)) => Ok(c),
        // read_creds already logged the sanitized corruption reason (when corrupt).
        Ok(None) | Err(_) => Err(fail(label, state, id, RefreshErrorKind::Other, None)),
    }
}

/// Log the classified outcome, record it as the account's last error, return it. A token host
/// that did not resolve (DNS) is not the account's fault: nothing is recorded and the account's
/// state is left as it was (the next refresh retries on the usual schedule;
/// [`crate::dnswatch`] logs the host's outage once).
fn fail(
    label: &str,
    state: &StateBook,
    id: &AccountId,
    kind: RefreshErrorKind,
    request_id: Option<String>,
) -> RefreshErrorKind {
    if kind.is_dns() {
        tracing::debug!(account = %id, outcome = %kind.detail(), "{label} failed: token host did not resolve");
        return kind;
    }
    tracing::warn!(
        account = %id,
        outcome = %kind.detail(),
        request_id = request_id.as_deref().unwrap_or("-"),
        "{label} failed"
    );
    state.record_error(
        id,
        ErrorRecord {
            at: OffsetDateTime::now_utc(),
            reason: FailReason::Refresh(kind),
            upstream_request_id: request_id,
        },
    );
    kind
}

impl<E: TokenEndpoint> Ctx<E> {
    fn fail(
        &self,
        id: &AccountId,
        kind: RefreshErrorKind,
        rid: Option<String>,
    ) -> RefreshErrorKind {
        fail(E::LABEL, &self.state, id, kind, rid)
    }

    /// The whole critical section; runs in a spawned task.
    async fn run(&self, id: &AccountId, force: bool, seen: &str, gate: Gate) -> RefreshResult {
        let label = E::LABEL;
        let _in_process = gate.lock_owned().await;
        let creds = load(label, &self.reg, &self.state, id)?;
        if let Some(r) = settled(label, &self.state, self.skew, id, &creds, force, Some(seen)) {
            return r;
        }

        // flock blocks the thread: acquire it off the async workers. `lock_existing` never
        // recreates the account's directory: an account moved out of this pool meanwhile
        // (`accounts export --transfer`) is gone, not resurrected as a lock-only directory.
        let flock = {
            let (reg, lock_id) = (self.reg.clone(), id.clone());
            tokio::task::spawn_blocking(move || reg.lock_existing(&lock_id))
                .await
                .map_err(|_| RefreshErrorKind::Other)?
                .map_err(|_| {
                    tracing::warn!(account = %id, "{label} could not take the account lock (account gone?)");
                    self.fail(id, RefreshErrorKind::Other, None)
                })?
        };
        let creds = load(label, &self.reg, &self.state, id)?;
        if let Some(r) = settled(label, &self.state, self.skew, id, &creds, force, Some(seen)) {
            return r;
        }
        self.refresh(id, creds, &flock).await
    }

    /// One token-endpoint call. The caller holds the account flock (`_flock` is the guard
    /// [`Registry::lock`] returned).
    async fn refresh(&self, id: &AccountId, cur: Credentials, _flock: &FileLock) -> RefreshResult {
        let label = E::LABEL;
        let old_rt = cur
            .refresh_token
            .clone()
            .ok_or_else(|| self.fail(id, RefreshErrorKind::Other, None))?;
        // Claude Code never retries a known-dead refresh token (S2 item 4); neither do we.
        if self.state.is_refresh_dead(id, &old_rt) {
            tracing::debug!(account = %id, "{label} skipped: refresh token known dead");
            return Err(RefreshErrorKind::InvalidGrant);
        }
        let req = self
            .endpoint
            .build_request(&cur, &old_rt)
            .map_err(|k| self.fail(id, k, None))?;
        let lim = Limits {
            header_wait: self.timeout,
            idle: self.timeout,
            deadline: Instant::now() + self.timeout,
        };

        let resp = match self.up.send(req, &lim).await {
            Ok(r) => r,
            Err(k) => return Err(self.fail(id, RefreshErrorKind::Network(k), None)),
        };
        let status = resp.status.as_u16();
        let request_id = E::request_id(&resp.headers);
        let body = match resp.body.text().await {
            Ok(b) => b,
            Err(k) => return Err(self.fail(id, RefreshErrorKind::Network(k), request_id)),
        };

        if !(200..300).contains(&status) {
            let kind = E::classify_failure(status, &body);
            E::on_rejected(&self.state, id, &old_rt, kind);
            return Err(self.fail(id, kind, request_id));
        }

        let now = OffsetDateTime::now_utc();
        let Some((access, next)) = E::next_credentials(id, cur, &old_rt, &body, now) else {
            return Err(self.fail(id, RefreshErrorKind::Other, request_id));
        };
        // Persist (atomically, before anyone uses the new token). The old refresh token may now be
        // dead server-side, so a failed write is retried once and otherwise reported loudly.
        let persisted = {
            let (reg, pid) = (self.reg.clone(), id.clone());
            tokio::task::spawn_blocking(move || {
                reg.write_creds_unlocked(&pid, &next)
                    .or_else(|_| reg.write_creds_unlocked(&pid, &next))
            })
            .await
        };
        if !matches!(persisted, Ok(Ok(()))) {
            tracing::error!(account = %id, "{label} succeeded but persisting the rotated credentials failed");
            return Err(self.fail(id, RefreshErrorKind::Other, request_id));
        }

        // A dead marker for the token we just spent is stale (a marker for any other token is not
        // ours to retire; the login flow owns that).
        if self.state.is_refresh_dead(id, &old_rt) {
            self.state.clear_refresh_dead(id, now);
        }
        // A refresh that works also settles an account whose stored state was unreadable.
        self.state.mark_verified(id, now);
        tracing::info!(account = %id, request_id = request_id.as_deref().unwrap_or("-"), "{label} ok");
        Ok(access)
    }
}
