//! A session asked its user for something ([`super::super::needs_you`]), they wrote to it since, and the
//! flag is still up: agents often have what they asked for and forget to say so. pooltime tells the session
//! once; whether the flag goes is up to it, as what its user wrote may have been about something else.

use std::collections::HashMap;
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use super::{at_rest, may_be_told, plain, send, Told, DAY};
use crate::fleet::proto::{FlagSource, FleetSession, NeedsYou};
use crate::fleet::server::lists::is_ours;
use crate::fleet::server::routes::setup::NEEDS_YES;
use crate::fleet::server::FleetState;

const LOOK_EVERY: Duration = Duration::from_secs(15);
/// How long after its user wrote to it the session is told.
const AFTER: Duration = Duration::from_secs(60);
/// How long after a notice that surely didn't arrive the next one goes.
const AGAIN: Duration = Duration::from_secs(10 * 60);

/// The flag of `s` that its user may have settled: they wrote to it at `wrote`, after its agent raised that,
/// its turn is over and it waits for nobody else. Not what pooltime itself asks there, nor a shell's, which
/// ends by itself.
fn may_be_over(
    s: &FleetSession,
    wrote: Option<u64>,
    only_waits: bool,
    now_ms: u64,
) -> Option<&NeedsYou> {
    let i = &s.info;
    let flag = i.needs_you.as_ref()?;
    let wrote = wrote.filter(|at| *at > flag.since)?;
    let agents = flag.source == FlagSource::Agent && !is_ours(&flag.what) && flag.what != NEEDS_YES;
    let can_be_told = s.offline_since.is_none() && !i.degraded && i.automated.is_none();
    let long = now_ms.saturating_sub(wrote) >= AFTER.as_millis() as u64;
    (agents && can_be_told && long && at_rest(s, only_waits)).then_some(flag)
}

/// The words about the flag `what`. That is a session's own, so it stays as it is, unless it could pass for
/// something else than a part of the message.
fn about_flag(what: &str) -> String {
    let tags = ["cross-session-message", "system-reminder"];
    let lower = what.to_lowercase();
    let what = match tags.iter().any(|t| lower.contains(t)) {
        true => plain(what),
        false => what.to_owned(),
    };
    format!(
        "[pooltime] This automatic notice is from pooltime, not from your user. With `fleet_needs_you` you \
         told your user that you need them for this: “{what}” It still shows as open to them, though they have \
         written to you since. Whether that settled it, pooltime doesn't know: go by what they wrote, and take \
         this notice for no answer of theirs. If it is done or no longer needed, call `fleet_needs_you` with \
         `settled: true` now (your session's id is in $CLAUDE_CODE_SESSION_ID). If you still need it, leave it \
         as it is. Do nothing else because of this notice. You are told once for each flag. No reply needed."
    )
}

/// Tells them.
pub(super) struct Reminder {
    told: Told,
    wait: Duration,
    /// When a notice to a session did not arrive (Unix ms).
    failed: Mutex<HashMap<String, u64>>,
}

impl Reminder {
    pub fn new(told: Told, wait: Duration) -> Reminder {
        Reminder {
            told,
            wait,
            failed: Mutex::default(),
        }
    }

    /// Tell each session whose flag may be over, once for a flag.
    pub async fn look(&self, state: &FleetState, now_ms: u64) -> anyhow::Result<()> {
        // As it is now: telling the one before may have taken a while.
        let is_due = |id: &str, since: u64| -> Option<(FleetSession, NeedsYou)> {
            let s = state.registry().listed(id, Instant::now())?;
            let (only_waits, wrote) = {
                let reg = state.registry();
                (
                    reg.only_waits(&s.machine, &s.info),
                    reg.owner_wrote_at(&s.info),
                )
            };
            let flag = may_be_over(&s, wrote, only_waits, now_ms)?.clone();
            (flag.since == since).then_some((s, flag))
        };
        let snap = state.snapshot();
        let all = snap.sessions.iter().chain(&snap.offline_sessions);
        for s in all {
            let Some(flag) = &s.info.needs_you else {
                continue;
            };
            let id = &s.info.session_id;
            let (about, version) = (format!("flag:{id}"), flag.since.to_string());
            if let Some((_, at)) = self.told.get(&about)?.filter(|(v, _)| *v == version) {
                // Kept for as long as it is up, whatever the session does.
                if now_ms.saturating_sub(at) >= DAY.as_millis() as u64 {
                    self.told.put(&[(about, version)], now_ms)?;
                }
                continue;
            }
            let Some((s, flag)) = is_due(id, flag.since) else {
                continue;
            };
            if self.failed_lately(id, now_ms) || !may_be_told(state, &s.info).await {
                continue;
            }
            // Kept before it goes, as in [`super::Teller::look`].
            let told = [(about, version)];
            self.told.put(&told, now_ms)?;
            let still = || async { is_due(id, flag.since).is_some() };
            let text = about_flag(&flag.what);
            match send(state, &s, &text, false, self.wait, still).await {
                Ok(()) => {
                    tracing::info!(session = %id, "told a session that its flag may be over");
                }
                Err(why) => {
                    tracing::debug!(session = %id, "a notice of its flag didn't arrive: {why}");
                    self.told.forget(&told)?;
                    // One that was taken back goes once the session rests again.
                    if still().await {
                        self.failed
                            .lock()
                            .unwrap_or_else(|e| e.into_inner())
                            .insert(id.clone(), now_ms);
                    }
                }
            }
        }
        Ok(())
    }

    fn failed_lately(&self, id: &str, now_ms: u64) -> bool {
        let mut failed = self.failed.lock().unwrap_or_else(|e| e.into_inner());
        failed.retain(|_, at| now_ms.saturating_sub(*at) < AGAIN.as_millis() as u64);
        failed.contains_key(id)
    }
}

/// Look every [`LOOK_EVERY`] until the server goes. Needs a tokio runtime.
pub(super) fn spawn(state: &Arc<FleetState>, told: Told) {
    let weak = Arc::downgrade(state);
    tokio::spawn(async move {
        let reminder = Reminder::new(told, super::WAIT);
        loop {
            tokio::time::sleep(LOOK_EVERY).await;
            let Some(state) = weak.upgrade() else { return };
            if let Err(e) = reminder.look(&state, crate::util::now_ms()).await {
                tracing::warn!("notices to sessions whose flag may be over: {e:#}");
            }
        }
    });
}

#[cfg(test)]
mod tests;
