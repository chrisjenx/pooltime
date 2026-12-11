//! The flow state machine both providers' sign-ins share. One flow = one [`Flow`] shared by the
//! expiry timer, the callback listener and the handle. The code can be spent exactly once:
//! [`Flow::claim`] moves `Awaiting -> Exchanging` atomically, whichever source (callback or paste)
//! gets there first wins, and expiry only fires from `Awaiting` (an exchange already in flight is
//! allowed to finish). The provider supplies the code exchange through [`Exchange`].

use std::future::Future;
use std::sync::{Arc, Mutex, MutexGuard};

use anyhow::{anyhow, Context};
use futures_util::future::BoxFuture;
use futures_util::FutureExt;
use rand::RngExt;
use time::OffsetDateTime;
use tokio::sync::{oneshot, watch};

use super::callback::{page_html, BoundCallback, CallbackEvent, Handler};
use super::pkce::state_eq;
use super::{parse_submission, FlowControl, PendingSignIn, SignInResult, SubmitError, FLOW_TTL};
use crate::accounts::{AccountId, Credentials, Identity, Registry, StateBook, Verify};
use crate::upstream::Upstream;

pub(super) fn lock<T>(m: &Mutex<T>) -> MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// The provider half of a flow, implemented on the provider's config type.
pub(super) trait Exchange: Sized + Send + Sync + 'static {
    /// Whether superseding a flow that is already exchanging still closes its listener.
    const SUPERSEDE_CLOSES_LISTENER: bool;
    /// The failure reason for a denied authorization redirect.
    fn denied(error: &str, on_hold: bool) -> String;
    /// Code -> tokens -> identity -> [`Flow::conclude`].
    fn exchange<'a>(
        flow: &'a Flow<Self>,
        code: &'a str,
    ) -> impl Future<Output = SignInResult> + Send + 'a;
}

#[derive(Clone, Copy, PartialEq, Eq)]
enum Phase {
    /// Waiting for a code.
    Awaiting,
    /// A code was claimed; the exchange is running.
    Exchanging,
    /// Finished (result delivered).
    Done,
}

/// Credentials exchanged for a not-yet-confirmed identity (`NeedsBinding`).
struct Held {
    creds: Credentials,
    got: Identity,
}

/// What a provider's `start` hands over to build a [`Flow`].
pub(super) struct FlowInit<C> {
    pub account: AccountId,
    pub cfg: C,
    pub registry: Arc<Registry>,
    pub state: Arc<StateBook>,
    pub upstream: Arc<Upstream>,
    pub verifier: String,
    pub oauth_state: String,
    /// The redirect URI of the authorize URL actually handed out (must be echoed to the token
    /// endpoint).
    pub redirect_uri: String,
}

pub(super) struct Flow<C> {
    pub account: AccountId,
    pub cfg: C,
    pub registry: Arc<Registry>,
    state: Arc<StateBook>,
    pub upstream: Arc<Upstream>,
    pub verifier: String,
    pub oauth_state: String,
    pub redirect_uri: String,
    phase: Mutex<Phase>,
    tx: Mutex<Option<oneshot::Sender<SignInResult>>>,
    held: Mutex<Option<Held>>,
    /// Flips to true when the flow ends (stops the timer and the listener).
    done: watch::Sender<bool>,
}

impl<C: Exchange> Flow<C> {
    /// A new flow awaiting its code, and the receiver of its result.
    pub(super) fn new(i: FlowInit<C>) -> (Arc<Self>, oneshot::Receiver<SignInResult>) {
        let (tx, rx) = oneshot::channel();
        let (done, _) = watch::channel(false);
        let flow = Arc::new(Flow {
            account: i.account,
            cfg: i.cfg,
            registry: i.registry,
            state: i.state,
            upstream: i.upstream,
            verifier: i.verifier,
            oauth_state: i.oauth_state,
            redirect_uri: i.redirect_uri,
            phase: Mutex::new(Phase::Awaiting),
            tx: Mutex::new(Some(tx)),
            held: Mutex::new(None),
            done,
        });
        (flow, rx)
    }

    /// Serve the localhost redirect on `bound` until the flow ends.
    pub(super) fn serve(self: &Arc<Self>, bound: BoundCallback) -> tokio::task::JoinHandle<()> {
        let f = self.clone();
        let handler: Handler = Arc::new(move |ev| {
            let f = f.clone();
            async move { f.on_callback(ev).await }.boxed()
        });
        let mut closed = self.done.subscribe();
        bound.serve(self.oauth_state.clone(), handler, async move {
            let _ = closed.wait_for(|d| *d).await;
        })
    }

    /// Start the expiry timer and wrap the flow in its [`PendingSignIn`].
    pub(super) fn pending(
        self: Arc<Self>,
        authorize_url: String,
        rx: oneshot::Receiver<SignInResult>,
    ) -> PendingSignIn {
        // Expiry: only an unclaimed flow expires.
        let f = self.clone();
        let mut closed = self.done.subscribe();
        tokio::spawn(async move {
            tokio::select! {
                _ = tokio::time::sleep(FLOW_TTL) => {
                    if f.claim() {
                        f.finish(SignInResult::Failed(
                            "sign-in expired (no code received within 5 minutes)".into(),
                        ));
                    }
                }
                _ = async { let _ = closed.wait_for(|d| *d).await; } => {}
            }
        });

        let id = hex::encode(rand::rng().random::<[u8; 16]>());
        PendingSignIn::new(
            id,
            authorize_url,
            OffsetDateTime::now_utc() + FLOW_TTL,
            rx,
            Arc::new(Ctl(self)),
        )
    }

    /// Spend the right to submit a code (once).
    fn claim(&self) -> bool {
        let mut p = lock(&self.phase);
        if *p == Phase::Awaiting {
            *p = Phase::Exchanging;
            true
        } else {
            false
        }
    }

    /// A newer sign-in replaces this one: an unclaimed flow fails as superseded (which closes its
    /// listener); one already exchanging its code finishes on its own (its listener closes too
    /// when [`Exchange::SUPERSEDE_CLOSES_LISTENER`]).
    pub(super) fn supersede(self: &Arc<Self>) {
        if self.claim() {
            self.finish(SignInResult::Failed("superseded by a new sign-in".into()));
        } else if C::SUPERSEDE_CLOSES_LISTENER {
            self.done.send_replace(true);
        }
    }

    /// Deliver the result, stop the timer and the listener. Idempotent.
    fn finish(self: &Arc<Self>, r: SignInResult) {
        {
            let mut p = lock(&self.phase);
            if *p == Phase::Done {
                return;
            }
            *p = Phase::Done;
        }
        if matches!(r, SignInResult::NeedsBinding { .. }) {
            // Held credentials are only good for one confirmation window.
            let f = self.clone();
            tokio::spawn(async move {
                tokio::time::sleep(FLOW_TTL).await;
                lock(&f.held).take();
            });
        }
        if let Some(tx) = lock(&self.tx).take() {
            let _ = tx.send(r);
        }
        self.done.send_replace(true);
    }

    /// Exchange the (already claimed) code, verify the identity, finish.
    async fn run(self: Arc<Self>, code: String) -> SignInResult {
        let r = C::exchange(&self, &code).await;
        self.finish(r.clone());
        r
    }

    /// The localhost redirect arrived (state already validated by the listener).
    async fn on_callback(self: Arc<Self>, ev: CallbackEvent) -> (axum::http::StatusCode, String) {
        use axum::http::StatusCode;
        if !self.claim() {
            return (
                StatusCode::BAD_REQUEST,
                page_html("This sign-in already finished or expired."),
            );
        }
        let r = match ev {
            CallbackEvent::Code(code) => self.clone().run(code).await,
            CallbackEvent::Denied { error, on_hold } => {
                let r = SignInResult::Failed(C::denied(&error, on_hold));
                self.finish(r.clone());
                r
            }
        };
        match r {
            SignInResult::Saved { .. } => (
                StatusCode::OK,
                page_html("Signed in. You can close this tab and return to pooltime."),
            ),
            SignInResult::NeedsBinding { .. } => (
                StatusCode::OK,
                page_html("Signed in. Return to pooltime to confirm which account this is."),
            ),
            SignInResult::Mismatch { .. } => (
                StatusCode::CONFLICT,
                page_html(
                    "This is a different account than the one being re-logged in. \
                     Nothing was saved; return to pooltime.",
                ),
            ),
            SignInResult::Failed(_) => (
                StatusCode::BAD_REQUEST,
                page_html("Sign-in failed. Return to pooltime for details."),
            ),
        }
    }
}

impl<C> Flow<C> {
    /// The account's stored credentials, if readable (a re-login keeps what they knew).
    pub(super) async fn prev_creds(&self) -> Option<Credentials> {
        let (reg, id) = (self.registry.clone(), self.account.clone());
        tokio::task::spawn_blocking(move || reg.read_creds(&id).ok().flatten())
            .await
            .ok()
            .flatten()
    }

    /// The end of an exchange: compare `got` with the account's baseline using `verify`, then
    /// save (`Match`), refuse (`Mismatch`) or hold the credentials for [`FlowControl::bind`].
    pub(super) async fn conclude(
        &self,
        creds: Credentials,
        got: Identity,
        verify: fn(&Identity, &Identity) -> Verify,
    ) -> SignInResult {
        let Some(meta) = self.registry.get(&self.account) else {
            return SignInResult::Failed("the account was removed during sign-in".into());
        };
        match verify(&meta.identity, &got) {
            Verify::Match => {
                let identity = merge(&meta.identity, got);
                match self.save(creds, identity.clone()).await {
                    Ok(()) => SignInResult::Saved { identity },
                    Err(e) => {
                        SignInResult::Failed(format!("could not save the credentials: {e:#}"))
                    }
                }
            }
            Verify::Mismatch => SignInResult::Mismatch {
                expected: meta.identity,
                got,
            },
            Verify::NoBaseline => {
                *lock(&self.held) = Some(Held {
                    creds,
                    got: got.clone(),
                });
                SignInResult::NeedsBinding { got }
            }
        }
    }

    /// Persist new credentials (under the account lock), retire a stale dead-refresh marker and
    /// record the identity baseline.
    async fn save(&self, creds: Credentials, identity: Identity) -> anyhow::Result<()> {
        // Credentials and identity under ONE held account lock: a concurrent delete waits for
        // both, and nothing recreates `account.toml` after it. Refused before writing anything
        // when the account is already gone.
        let (reg, id) = (self.registry.clone(), self.account.clone());
        let meta_saved = tokio::task::spawn_blocking(move || -> anyhow::Result<bool> {
            let _guard = reg.lock_existing(&id)?;
            reg.write_creds_unlocked(&id, &creds)?;
            let meta_saved = reg.get(&id).is_some_and(|mut m| {
                m.identity = identity;
                reg.upsert_unlocked(m).is_ok()
            });
            Ok(meta_saved)
        })
        .await
        .context("saving credentials panicked")??;
        // The binding constraint from Task 15: refresh never clears markers for tokens it did not
        // spend, so a successful login must.
        self.state
            .clear_refresh_dead(&self.account, OffsetDateTime::now_utc());
        // A first login turns `needs_login` into `ready` without any state change.
        self.state.notify_changed();
        if !meta_saved {
            // The credentials are saved and usable; a missing baseline only means the next login
            // asks for confirmation again.
            tracing::warn!(account = %self.account, "signed in but could not update the account identity");
        }
        Ok(())
    }

    async fn bind(self: Arc<Self>) -> anyhow::Result<Identity> {
        let held = lock(&self.held).take().ok_or_else(|| {
            anyhow!("nothing to confirm: the sign-in did not need binding, was already bound, or the confirmation window passed")
        })?;
        match self.save(held.creds.clone(), held.got.clone()).await {
            Ok(()) => Ok(held.got),
            Err(e) => {
                *lock(&self.held) = Some(held);
                Err(e)
            }
        }
    }
}

/// `got` over `old`: fresh values win, fields not reported keep their old value.
pub(super) fn merge(old: &Identity, got: Identity) -> Identity {
    Identity {
        account_uuid: got.account_uuid.or_else(|| old.account_uuid.clone()),
        email: got.email.or_else(|| old.email.clone()),
        org_uuid: got.org_uuid.or_else(|| old.org_uuid.clone()),
    }
}

struct Ctl<C>(Arc<Flow<C>>);

impl<C: Exchange> FlowControl for Ctl<C> {
    fn submit_code(&self, pasted: &str) -> Result<(), SubmitError> {
        let (code, state) = parse_submission(pasted)?;
        if !state_eq(&state, &self.0.oauth_state) {
            return Err(SubmitError::StateMismatch);
        }
        if !self.0.claim() {
            return Err(SubmitError::AlreadyUsed);
        }
        let flow = self.0.clone();
        tokio::spawn(async move {
            flow.run(code).await;
        });
        Ok(())
    }

    fn bind(&self) -> BoxFuture<'static, anyhow::Result<Identity>> {
        // Its own task: a confirm request that goes away mid-save must not drop the held
        // credentials half-saved.
        let task = tokio::spawn(self.0.clone().bind());
        async move {
            task.await
                .map_err(|_| anyhow!("saving the confirmed sign-in failed"))?
        }
        .boxed()
    }

    fn supersede(&self) {
        self.0.supersede();
    }
}
