//! Alert events and their notifications (spec §4 "Alerts", §16).
//!
//! Events:
//! - **Expiring** at each `alerts.warn_days` threshold N: the recorded refresh-token expiry is
//!   within N days and still ahead (`0 < expiry - now <= N days`). Key
//!   `<account>:expiring_<N>d:<refresh_expires_at>`. An unknown expiry never fires; nor does an
//!   account already `needs_login`. When several thresholds are crossed at once (e.g. the first
//!   start with 12 hours left) every key is recorded and one notification is shown.
//! - **Entering** `needs_login`, `billing` or `erroring`. Key `<account>:<state>:<since>`. Only a
//!   state the account was not in at the previous evaluation counts (in memory), so an
//!   `erroring` streak whose start drifts as old failures age out does not re-alert. After a
//!   restart a still-dead account is checked against the persisted keys again: a dead account
//!   notifies once ever per `since`, including on the very first start. An unknown `since`
//!   makes the key `<account>:<state>:unknown`; once recorded it suppresses every later entry
//!   into that state with an unknown `since`, in this process and after restarts alike, until
//!   retention prunes the row. That is intended: without a start time, re-entries cannot be told
//!   apart, and at most once beats spam.
//!   A `billing` problem is also sent at most once a day per account ([`BILLING_QUIET`]): a usage
//!   check that works clears the state ([`crate::accounts::StateBook::replace_poll_snapshot`]) and
//!   the next request may be refused again, minutes later and with a new `since`. One that is still
//!   there when the day is over is sent then.
//!   An account that is `erroring` with its token host down as
//!   the latest failure ([`is_outage`]) is alerted once that has lasted [`OUTAGE_GRACE`]: it hits every
//!   account at once, nobody can do anything about it, and it is mostly over sooner.
//! - **Runway** (pool-wide): the runway forecast ([`crate::analytics::runway`]) is at risk, i.e.
//!   at the current burn rate the pool runs out of 7-day quota at least `alerts.runway_warn_hours`
//!   before capacity comes back (`0` disables it). Key `pool:runway:<cycle>`, where the cycle is
//!   the earliest upcoming 7-day reset of a usable account (`unknown` when none is known); a key
//!   recorded for a cycle within an hour of it counts as the same cycle (`resets_at` jitters).
//!   So it notifies at most once per reset cycle: after an account resets, a pool still at risk
//!   alerts again. Message e.g. "At the current rate the pool runs out ~14h before the next reset
//!   (Thu 09:00)", times in local time.
//!
//! Each key is written to `alerts_sent` *before* the notification is shown, and a failed send
//! keeps the row: at most once beats spam. `alerts.notify = false` records and logs events but
//! shows nothing. Evaluation runs in the daemon only ([`spawn_alerts`]): every
//! [`super::HEALTH_TICK`] and, debounced by [`DEBOUNCE`], when the state book reports a change;
//! never per request. The CLI never notifies.

use std::collections::HashMap;
use std::sync::Arc;
use std::time::Duration as StdDuration;

use time::{Duration, OffsetDateTime, UtcOffset};
use tokio::task::JoinHandle;

use super::notify::{Notification, Notifier};
use super::states::is_outage;
use crate::accounts::{AccountId, AccountStatus};
use crate::analytics::local_offset;
use crate::analytics::runway::{self, Runway};
use crate::server::mgmt::{AccountView, CredsInfo};
use crate::server::AppState;
use crate::store::Store;

/// Quiet time after a state-book change before evaluating (changes come in bursts).
pub const DEBOUNCE: StdDuration = StdDuration::from_secs(2);

/// How long a token host may be down before the accounts it makes `erroring` are alerted.
const OUTAGE_GRACE: Duration = Duration::minutes(10);

const RELOGIN: &str = "open pooltime → Re-login";
const OPEN: &str = "open pooltime";

/// What alerts need to know about one account.
#[derive(Debug, Clone, PartialEq, Eq)]
pub struct AlertInput {
    pub id: AccountId,
    /// The one state the account shows.
    pub status: AccountStatus,
    /// When it entered `status` (`None` = unknown).
    pub since: Option<OffsetDateTime>,
    /// Recorded refresh-token expiry (`None` = unknown).
    pub refresh_expires_at: Option<OffsetDateTime>,
}

impl From<&AccountView> for AlertInput {
    fn from(v: &AccountView) -> Self {
        AlertInput {
            id: v.meta.id.clone(),
            status: v.status.clone(),
            since: v.status_since,
            refresh_expires_at: match &v.creds {
                CredsInfo::Present {
                    refresh_expires_at, ..
                } => *refresh_expires_at,
                _ => None,
            },
        }
    }
}

/// One alert: the dedup keys it records and what it shows.
#[derive(Debug, Clone, PartialEq, Eq)]
struct Event {
    /// The account (or `pool` for a pool-wide event).
    subject: String,
    keys: Vec<String>,
    /// Also suppressed by what is recorded already.
    near: Option<Near>,
    message: String,
    action: &'static str,
}

/// A recorded alert that stands for a new one.
#[derive(Debug, Clone, PartialEq, Eq)]
enum Near {
    /// A `<prefix><unix>` key within [`NEAR_SECS`] of this time (the runway's reset cycle, whose
    /// `resets_at` jitters by seconds).
    Time(&'static str, i64),
    /// A key with this prefix, recorded less than this long ago.
    Sent(String, Duration),
}

/// What [`Alerts::fire`] finds of an event.
enum Fresh {
    Yes,
    /// Sent before.
    No,
    /// Not now, but if it is still so when the quiet time is over.
    Later,
}

/// How long an account's billing problem is not sent again, whatever its start.
const BILLING_QUIET: Duration = Duration::days(1);
/// Runway keys: `pool:runway:<cycle>`.
const RUNWAY_PREFIX: &str = "pool:runway:";
/// Two reset-cycle times this close are the same cycle.
const NEAR_SECS: i64 = crate::store::usage_history::RESET_ADVANCE_SECS;

/// The alert evaluator: remembers the states seen at the previous evaluation.
pub struct Alerts {
    store: Arc<Store>,
    notifier: Arc<dyn Notifier>,
    warn_days: Vec<u32>,
    notify: bool,
    url: String,
    prev: HashMap<AccountId, &'static str>,
    /// Since when each account is `erroring` because its token host is down, as far as seen: the
    /// state's own start moves on while requests go on failing.
    outages: HashMap<AccountId, OffsetDateTime>,
}

impl Alerts {
    /// `url` is what a click opens (the plain dashboard URL: never a key).
    pub fn new(
        store: Arc<Store>,
        notifier: Arc<dyn Notifier>,
        warn_days: Vec<u32>,
        notify: bool,
        url: String,
    ) -> Alerts {
        Alerts {
            store,
            notifier,
            warn_days,
            notify,
            url,
            prev: HashMap::new(),
            outages: HashMap::new(),
        }
    }

    /// Fire every new event for `accounts` at `now`. Returns the notifications due (shown unless
    /// `alerts.notify` is off).
    pub async fn evaluate(
        &mut self,
        accounts: &[AlertInput],
        now: OffsetDateTime,
    ) -> Vec<Notification> {
        self.outages = accounts
            .iter()
            .filter_map(|a| {
                let since = outage_since(a)?;
                let known = self.outages.get(&a.id);
                Some((a.id.clone(), known.map_or(since, |k| since.min(*k))))
            })
            .collect();
        // An outage too young to be said raises nothing now, and is not seen yet: it is if it lasts.
        let young = |a: &AlertInput| {
            self.prev.get(&a.id) != Some(&a.status.label())
                && (self.outages.get(&a.id)).is_some_and(|since| now - *since < OUTAGE_GRACE)
        };
        let mut prev = self.prev.clone();
        for a in accounts.iter().filter(|a| young(a)) {
            prev.insert(a.id.clone(), a.status.label());
        }
        let mut seen: HashMap<AccountId, &'static str> = accounts
            .iter()
            .filter(|a| !young(a))
            .map(|a| (a.id.clone(), a.status.label()))
            .collect();
        let mut due = Vec::new();
        for ev in events(accounts, &self.warn_days, &prev, now) {
            match self.fire(&ev, now).await {
                Ok(Some(n)) => due.push(n),
                Ok(None) => {}
                Err(()) => {
                    // Retried next time: the account counts as not seen, unless it was in this
                    // state before (then the state's own alert is not the one that is owed).
                    let id = accounts
                        .iter()
                        .map(|a| &a.id)
                        .find(|id| id.as_str() == ev.subject);
                    if let Some(id) = id {
                        if self.prev.get(id) != seen.get(id) {
                            seen.remove(id);
                        }
                    }
                }
            }
        }
        self.prev = seen;
        due
    }

    /// Fire the runway event for forecast `r` at `now`, at most once per reset cycle (see the
    /// module docs). Returns the notification when it is due.
    pub async fn evaluate_runway(
        &mut self,
        r: Option<&Runway>,
        now: OffsetDateTime,
    ) -> Option<Notification> {
        let ev = runway_event(r?, now, local_offset(now))?;
        self.fire(&ev, now).await.ok().flatten()
    }

    /// Record `ev`'s keys, then show it when one of them is new (and no key near it was
    /// recorded). `Err` when it is to be tried again: the keys could not be recorded (nothing
    /// shown; logged), or it is too soon after another one ([`Near::Sent`]).
    async fn fire(&self, ev: &Event, now: OffsetDateTime) -> Result<Option<Notification>, ()> {
        let (keys, near) = (ev.keys.clone(), ev.near.clone());
        let ts = now.unix_timestamp();
        // Recorded before anything is shown; only a key new to the table fires.
        match self
            .store
            .exec(move |conn| {
                let tx = conn.transaction()?;
                let mut near_hit = false;
                let later = matches!(near, Some(Near::Sent(..)));
                match near {
                    Some(Near::Time(prefix, at)) => {
                        let mut st = tx.prepare(
                            "SELECT key FROM alerts_sent WHERE substr(key, 1, length(?1)) = ?1",
                        )?;
                        let rows = st.query_map([prefix], |r| r.get::<_, String>(0))?;
                        for k in rows {
                            near_hit |= k?[prefix.len()..]
                                .parse::<i64>()
                                .is_ok_and(|t| (t - at).abs() <= NEAR_SECS);
                        }
                    }
                    Some(Near::Sent(prefix, quiet)) => {
                        near_hit = tx.query_row(
                            "SELECT EXISTS(SELECT 1 FROM alerts_sent
                             WHERE substr(key, 1, length(?1)) = ?1 AND ts > ?2)",
                            rusqlite::params![prefix, ts - quiet.whole_seconds()],
                            |r| r.get(0),
                        )?;
                    }
                    None => {}
                }
                if near_hit {
                    return Ok(if later { Fresh::Later } else { Fresh::No });
                }
                let mut fresh = false;
                for k in &keys {
                    fresh |= tx.execute(
                        "INSERT OR IGNORE INTO alerts_sent(key, ts) VALUES (?1, ?2)",
                        rusqlite::params![k, ts],
                    )? == 1;
                }
                tx.commit()?;
                Ok(if fresh { Fresh::Yes } else { Fresh::No })
            })
            .await
        {
            Ok(Fresh::Yes) => {}
            Ok(Fresh::No) => return Ok(None),
            Ok(Fresh::Later) => return Err(()),
            Err(e) => {
                tracing::warn!(subject = %ev.subject, error = %format!("{e:#}"), "could not record alert");
                return Err(());
            }
        }
        let n = Notification {
            message: ev.message.clone(),
            action: ev.action.to_string(),
            url: self.url.clone(),
        };
        tracing::info!(
            subject = %ev.subject,
            event = %ev.keys.join(","),
            notify = self.notify,
            "alert: {}",
            n.message
        );
        if self.notify {
            let (notifier, note) = (self.notifier.clone(), n.clone());
            match crate::background::blocking(move || notifier.notify(&note)).await {
                Ok(Ok(())) => {}
                Ok(Err(e)) => {
                    tracing::warn!(subject = %ev.subject, error = %format!("{e:#}"), "alert notification failed")
                }
                Err(e) => {
                    tracing::warn!(subject = %ev.subject, error = %e, "alert notification task failed")
                }
            }
        }
        Ok(Some(n))
    }
}

/// The runway event of an at-risk forecast at `now` (times shown in `offset`); `None` when not
/// at risk, or while the rate covers less than a full day (a fresh install's first heavy session
/// is not a trend).
fn runway_event(r: &Runway, now: OffsetDateTime, offset: UtcOffset) -> Option<Event> {
    if !r.at_risk || r.low_confidence {
        return None;
    }
    let cycle = r.cycle.map_or("unknown".to_string(), |c| c.to_string());
    Some(Event {
        subject: "pool".into(),
        keys: vec![format!("{RUNWAY_PREFIX}{cycle}")],
        near: r.cycle.map(|c| Near::Time(RUNWAY_PREFIX, c)),
        message: runway::message(r, now, offset)?,
        action: OPEN,
    })
}

/// Since when `a` is `erroring`, when its latest failure was its token host being down.
fn outage_since(a: &AlertInput) -> Option<OffsetDateTime> {
    a.since
        .filter(|_| matches!(&a.status, AccountStatus::Erroring { class, .. } if is_outage(class)))
}

/// The events `accounts` raise at `now`, given the states seen at the previous evaluation.
fn events(
    accounts: &[AlertInput],
    warn_days: &[u32],
    prev: &HashMap<AccountId, &'static str>,
    now: OffsetDateTime,
) -> Vec<Event> {
    let mut out = Vec::new();
    for a in accounts {
        let label = a.status.label();
        if matches!(
            a.status,
            AccountStatus::NeedsLogin | AccountStatus::Billing | AccountStatus::Erroring { .. }
        ) {
            if prev.get(&a.id) != Some(&label) {
                let since = a
                    .since
                    .map_or("unknown".to_string(), |s| s.unix_timestamp().to_string());
                let (message, action) = match a.status {
                    AccountStatus::NeedsLogin => (format!("{} needs login", a.id), RELOGIN),
                    AccountStatus::Billing => (format!("{} has a billing problem", a.id), OPEN),
                    _ => (format!("{} is erroring", a.id), OPEN),
                };
                out.push(Event {
                    subject: a.id.to_string(),
                    keys: vec![format!("{}:{label}:{since}", a.id)],
                    near: (a.status == AccountStatus::Billing)
                        .then(|| Near::Sent(format!("{}:{label}:", a.id), BILLING_QUIET)),
                    message,
                    action,
                });
            }
            if a.status == AccountStatus::NeedsLogin {
                continue;
            }
        }
        // Clock-driven: every crossed threshold, still ahead of the expiry.
        let Some(at) = a.refresh_expires_at else {
            continue;
        };
        let left = at - now;
        if left <= Duration::ZERO {
            continue;
        }
        let mut crossed: Vec<u32> = warn_days
            .iter()
            .copied()
            .filter(|n| left <= Duration::days(i64::from(*n)))
            .collect();
        if crossed.is_empty() {
            continue;
        }
        crossed.sort_unstable();
        crossed.dedup();
        let days = (left.whole_seconds() + 86_399) / 86_400;
        let unit = if days == 1 { "day" } else { "days" };
        out.push(Event {
            subject: a.id.to_string(),
            near: None,
            keys: crossed
                .iter()
                .map(|n| format!("{}:expiring_{n}d:{}", a.id, at.unix_timestamp()))
                .collect(),
            message: format!("{} login expires in {days} {unit}", a.id),
            action: RELOGIN,
        });
    }
    out
}

/// `http://<addr>/`: the dashboard as a click target (no key; the browser holds the session).
pub fn dashboard_url(app: &AppState) -> String {
    format!(
        "http://{}/",
        crate::server::health::probe_addr(app.cfg.host, app.cfg.port)
    )
}

/// Run alert evaluation for the daemon's lifetime (abort the handle to stop it).
pub fn spawn_alerts(app: Arc<AppState>, notifier: Arc<dyn Notifier>) -> JoinHandle<()> {
    crate::background::spawn(async move {
        let mut alerts = Alerts::new(
            app.store.clone(),
            notifier,
            app.cfg.alerts.warn_days.clone(),
            app.cfg.alerts.notify,
            dashboard_url(&app),
        );
        let mut changes = Some(app.state.changes());
        let mut tick = tokio::time::interval(super::HEALTH_TICK);
        tick.set_missed_tick_behavior(tokio::time::MissedTickBehavior::Delay);
        loop {
            let changed = tokio::select! {
                _ = tick.tick() => false,
                r = async { changes.as_mut().expect("guarded").changed().await }, if changes.is_some() => {
                    if r.is_err() {
                        changes = None; // the book is gone: ticks only
                    }
                    r.is_ok()
                }
            };
            if changed {
                tokio::time::sleep(DEBOUNCE).await;
            }
            // Changes up to here are covered by this evaluation.
            if let Some(c) = changes.as_mut() {
                c.borrow_and_update();
            }
            let now = OffsetDateTime::now_utc();
            let round = async {
                match crate::server::mgmt::try_gather(&app, now).await {
                    Ok(inputs) => {
                        let accounts: Vec<AlertInput> =
                            inputs.accounts.iter().map(AlertInput::from).collect();
                        alerts.evaluate(&accounts, now).await;
                        let forecast = runway::current(&app, now).await;
                        alerts.evaluate_runway(forecast.as_ref(), now).await;
                    }
                    Err(e) => tracing::warn!(error = %e, "alerts: could not read the pool"),
                }
            };
            crate::logging::catch_panic("alerts", round).await;
        }
    })
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::health::notify::RecordingNotifier;
    use time::macros::datetime;

    const NOW: OffsetDateTime = datetime!(2026-11-07 12:00 UTC);
    const URL: &str = "http://127.0.0.1:3460/";

    fn id(s: &str) -> AccountId {
        s.parse().unwrap()
    }

    fn acct(
        name: &str,
        status: AccountStatus,
        since: Option<OffsetDateTime>,
        exp: Option<OffsetDateTime>,
    ) -> AlertInput {
        AlertInput {
            id: id(name),
            status,
            since,
            refresh_expires_at: exp,
        }
    }

    fn alerts(store: &Arc<Store>, rec: &Arc<RecordingNotifier>, notify: bool) -> Alerts {
        Alerts::new(
            store.clone(),
            rec.clone(),
            vec![3, 1],
            notify,
            URL.to_string(),
        )
    }

    fn messages(rec: &RecordingNotifier) -> Vec<String> {
        rec.sent().into_iter().map(|n| n.message).collect()
    }

    fn rows(store: &Store) -> Vec<String> {
        store
            .read(|c| {
                let mut st = c.prepare("SELECT key FROM alerts_sent ORDER BY key")?;
                let keys = st
                    .query_map([], |r| r.get::<_, String>(0))?
                    .collect::<Result<Vec<_>, _>>()?;
                Ok(keys)
            })
            .unwrap()
    }

    #[tokio::test]
    async fn each_event_notifies_once_across_restarts() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("pooltime.db");
        let dead_since = NOW - Duration::hours(5);
        let exp_at = NOW + Duration::days(2);
        let pool = |now: OffsetDateTime| {
            vec![
                acct("dead", AccountStatus::NeedsLogin, Some(dead_since), None),
                acct(
                    "soon",
                    AccountStatus::Expiring { expires_at: exp_at },
                    Some(exp_at - Duration::days(3)),
                    Some(exp_at),
                ),
                acct(
                    "fine",
                    AccountStatus::Ready,
                    None,
                    Some(now + Duration::days(20)),
                ),
                // Unknown expiry: never alerts as expiring.
                acct("unknown", AccountStatus::Ready, None, None),
            ]
        };

        let rec = Arc::new(RecordingNotifier::default());
        {
            let store = Arc::new(Store::open(&db).unwrap());
            let mut a = alerts(&store, &rec, true);
            let fired = a.evaluate(&pool(NOW), NOW).await;
            assert_eq!(fired.len(), 2);
            assert_eq!(
                messages(&rec),
                vec!["dead needs login", "soon login expires in 2 days"]
            );
            let first = rec.sent();
            assert_eq!(first[0].action, "open pooltime → Re-login");
            assert_eq!(first[0].url, URL);
            assert!(first[0].text().ends_with("open pooltime → Re-login"));
            // Again, same process: nothing new.
            assert!(a.evaluate(&pool(NOW), NOW).await.is_empty());
            assert_eq!(
                rows(&store),
                vec![
                    format!("dead:needs_login:{}", dead_since.unix_timestamp()),
                    format!("soon:expiring_3d:{}", exp_at.unix_timestamp()),
                ]
            );
        }

        // Restart: a fresh evaluator over the reopened database remembers everything.
        let store = Arc::new(Store::open(&db).unwrap());
        let mut a = alerts(&store, &rec, true);
        assert!(a.evaluate(&pool(NOW), NOW).await.is_empty());
        assert_eq!(rec.sent().len(), 2);

        // The 1-day threshold is its own event, once.
        let later = NOW + Duration::hours(36);
        assert_eq!(a.evaluate(&pool(later), later).await.len(), 1);
        assert_eq!(messages(&rec)[2], "soon login expires in 1 day");
        assert!(a.evaluate(&pool(later), later).await.is_empty());
        // Past the expiry: no expiring alert (the probe decides what it is now).
        let past = exp_at + Duration::hours(1);
        assert!(a.evaluate(&pool(past), past).await.is_empty());

        // Re-login, then dead again later: a new event.
        let fixed = vec![acct("dead", AccountStatus::Ready, Some(NOW), None)];
        assert!(a.evaluate(&fixed, later).await.is_empty());
        let again = later + Duration::hours(1);
        let dead_again = vec![acct("dead", AccountStatus::NeedsLogin, Some(again), None)];
        assert_eq!(a.evaluate(&dead_again, again).await.len(), 1);
        assert_eq!(messages(&rec)[3], "dead needs login");
        assert_eq!(rec.sent().len(), 4);
    }

    #[tokio::test]
    async fn first_start_with_hours_left_records_every_threshold_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("p.db")).unwrap());
        let rec = Arc::new(RecordingNotifier::default());
        let mut a = alerts(&store, &rec, true);
        let at = NOW + Duration::hours(12);
        let pool = vec![acct(
            "soon",
            AccountStatus::Expiring { expires_at: at },
            None,
            Some(at),
        )];
        assert_eq!(a.evaluate(&pool, NOW).await.len(), 1);
        assert_eq!(messages(&rec), vec!["soon login expires in 1 day"]);
        assert_eq!(
            rows(&store),
            vec![
                format!("soon:expiring_1d:{}", at.unix_timestamp()),
                format!("soon:expiring_3d:{}", at.unix_timestamp()),
            ]
        );
    }

    #[tokio::test]
    async fn drifting_erroring_since_alerts_once_billing_and_erroring_texts() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("p.db")).unwrap());
        let rec = Arc::new(RecordingNotifier::default());
        let mut a = alerts(&store, &rec, true);
        let err = || AccountStatus::Erroring {
            class: "refresh:server:503".into(),
            count: 3,
        };
        let t1 = vec![
            acct("flaky", err(), Some(NOW - Duration::minutes(10)), None),
            acct("held", AccountStatus::Billing, Some(NOW), None),
        ];
        assert_eq!(a.evaluate(&t1, NOW).await.len(), 2);
        // The streak start moves forward as old failures age out: still the same episode.
        let t2 = vec![acct(
            "flaky",
            err(),
            Some(NOW + Duration::minutes(10)),
            None,
        )];
        assert!(a.evaluate(&t2, NOW).await.is_empty());
        assert_eq!(
            messages(&rec),
            vec!["flaky is erroring", "held has a billing problem"]
        );
        assert!(rec.sent().iter().all(|n| n.action == "open pooltime"));
    }

    #[tokio::test]
    async fn billing_that_comes_and_goes_alerts_once_a_day() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("p.db");
        let rec = Arc::new(RecordingNotifier::default());
        let held = |since| vec![acct("held", AccountStatus::Billing, since, None)];
        let ready = |at| vec![acct("held", AccountStatus::Ready, Some(at), None)];
        {
            let store = Arc::new(Store::open(&db).unwrap());
            let mut a = alerts(&store, &rec, true);
            assert_eq!(a.evaluate(&held(Some(NOW)), NOW).await.len(), 1);
            // Each usage check clears the refusal, and the next request meets it again.
            for h in 1..24 {
                let at = NOW + Duration::hours(h);
                a.evaluate(&ready(at), at).await;
                let fired = a.evaluate(&held(Some(at)), at).await;
                assert!(fired.is_empty(), "again after {h} h");
            }
            // Another account, and another problem of this one, are alerts of their own.
            let at = NOW + Duration::hours(2);
            let other = vec![
                acct("held", AccountStatus::NeedsLogin, Some(at), None),
                acct("held2", AccountStatus::Billing, Some(at), None),
            ];
            assert_eq!(a.evaluate(&other, at).await.len(), 2);
        }
        // Across a restart, and with an unknown start.
        let store = Arc::new(Store::open(&db).unwrap());
        let at = NOW + Duration::hours(3);
        for since in [Some(at), None] {
            let mut a = alerts(&store, &rec, true);
            assert!(a.evaluate(&held(since), at).await.is_empty(), "{since:?}");
        }
        // A day after the alert it is said again, once.
        let later = NOW + Duration::hours(25);
        let mut a = alerts(&store, &rec, true);
        assert_eq!(a.evaluate(&held(Some(later)), later).await.len(), 1);
        let after = later + Duration::minutes(5);
        a.evaluate(&ready(after), after).await;
        assert!(a.evaluate(&held(Some(after)), after).await.is_empty());
        // One that stays is not lost: it is said when the day is over, and once.
        for (hours, fired) in [(1, 0), (23, 0), (24, 1), (25, 0), (60, 0)] {
            let at = later + Duration::hours(hours);
            let got = a.evaluate(&held(Some(after)), at).await.len();
            assert_eq!(got, fired, "{hours} h after the alert");
        }
        // While one is held back, the account's other problems are still said, each time.
        for hours in [61, 63, 65, 67] {
            let at = later + Duration::hours(hours);
            let dead = [acct("held", AccountStatus::NeedsLogin, Some(at), None)];
            assert_eq!(a.evaluate(&dead, at).await.len(), 1, "{hours} h");
            let back = at + Duration::hours(1);
            a.evaluate(&held(Some(back)), back).await;
        }
    }

    #[tokio::test]
    async fn a_short_outage_of_the_token_host_alerts_nobody() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("p.db")).unwrap());
        let rec = Arc::new(RecordingNotifier::default());
        let mut a = alerts(&store, &rec, true);
        let pool = |class: &str, since| -> Vec<AlertInput> {
            let class = class.to_string();
            let err = AccountStatus::Erroring { class, count: 3 };
            let of = |name| acct(name, err.clone(), since, None);
            vec![of("one"), of("two")]
        };
        let at = |min| NOW + Duration::minutes(min);
        let ready = [acct("one", AccountStatus::Ready, None, None)];
        for class in ["refresh:server:503", "refresh:network:connect"] {
            // Nobody can do anything about it, and it is over after some minutes.
            for min in [1, 5, 9] {
                let fired = a.evaluate(&pool(class, Some(NOW)), at(min)).await;
                assert!(fired.is_empty(), "{class} after {min} min");
            }
            assert!(a.evaluate(&ready, at(9)).await.is_empty());
        }
        assert!(rows(&store).is_empty(), "nothing is kept of it");
        // One that lasts is said, once; so is an unknown start.
        let class = "refresh:server:503";
        assert!(a.evaluate(&pool(class, Some(NOW)), at(5)).await.is_empty());
        assert_eq!(a.evaluate(&pool(class, Some(NOW)), at(10)).await.len(), 2);
        assert!(a.evaluate(&pool(class, Some(NOW)), at(11)).await.is_empty());
        // Its start moves as old failures age out: still the same one.
        for (since, now) in [(5, 14), (5, 16)] {
            let fired = a.evaluate(&pool(class, Some(at(since))), at(now)).await;
            assert!(fired.is_empty(), "again after {now} min");
        }
        a.evaluate(&ready, at(12)).await;
        assert_eq!(a.evaluate(&pool(class, None), at(12)).await.len(), 2);
        // Anything else is said at once.
        a.evaluate(&ready, at(20)).await;
        for class in ["status:401", "access_denied", "refresh:server:403"] {
            a.evaluate(&ready, at(20)).await;
            let since = Some(at(20) + Duration::seconds(class.len() as i64));
            assert_eq!(
                a.evaluate(&pool(class, since), at(20)).await.len(),
                2,
                "{class}"
            );
        }
    }

    /// A streak remembers only its last failures: on a busy pool its start moves with the clock.
    #[tokio::test]
    async fn a_long_outage_is_alerted_however_many_requests_fail() {
        use crate::health::states::ErrorStreak;
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("p.db")).unwrap());
        let rec = Arc::new(RecordingNotifier::default());
        let mut a = alerts(&store, &rec, true);
        let mut streak = ErrorStreak::default();
        let mut alerted = Vec::new();
        for min in 0..40 {
            let at = NOW + Duration::minutes(min);
            for s in 0..20 {
                streak.record("refresh:server:503".into(), at + Duration::seconds(s));
            }
            let now = at + Duration::seconds(30);
            let e = streak.current(now).unwrap();
            let (class, count) = (e.class, e.count);
            let err = AccountStatus::Erroring { class, count };
            let pool = [acct("busy", err, Some(e.since), None)];
            if !a.evaluate(&pool, now).await.is_empty() {
                alerted.push(min);
            }
        }
        assert_eq!(alerted, [10]);
    }

    #[tokio::test]
    async fn notify_off_or_failing_send_still_records_once() {
        let dir = tempfile::tempdir().unwrap();
        let store = Arc::new(Store::open(&dir.path().join("p.db")).unwrap());
        let dead = vec![acct("dead", AccountStatus::NeedsLogin, Some(NOW), None)];

        // Off: the event is due and recorded, nothing is shown.
        let rec = Arc::new(RecordingNotifier::default());
        let mut off = alerts(&store, &rec, false);
        assert_eq!(off.evaluate(&dead, NOW).await.len(), 1);
        assert!(rec.sent().is_empty());
        assert_eq!(rows(&store).len(), 1);

        // A failing send keeps its row: no retry storm.
        let failing = Arc::new(RecordingNotifier::failing());
        let mut a = alerts(&store, &failing, true);
        let held = vec![acct("held", AccountStatus::Billing, Some(NOW), None)];
        assert_eq!(a.evaluate(&held, NOW).await.len(), 1);
        assert_eq!(failing.sent().len(), 1);
        let mut b = alerts(&store, &failing, true);
        assert!(b.evaluate(&held, NOW).await.is_empty());
        assert_eq!(failing.sent().len(), 1);
        assert_eq!(rows(&store).len(), 2);
    }

    fn at_risk(cycle: Option<i64>, short_by: i64) -> Runway {
        let ex = NOW + Duration::hours(10);
        Runway {
            state: "short",
            rate_per_hour: Some(0.05),
            rate_window_hours: Some(24.0),
            headroom: 0.5,
            exhausts_at: Some(ex),
            next_reset: Some(ex + Duration::seconds(short_by)),
            short_by_secs: Some(short_by),
            at_risk: true,
            warn_hours: 6,
            low_confidence: false,
            cycle,
        }
    }

    #[tokio::test]
    async fn runway_alerts_once_per_reset_cycle() {
        let dir = tempfile::tempdir().unwrap();
        let db = dir.path().join("p.db");
        let rec = Arc::new(RecordingNotifier::default());
        let cycle = NOW.unix_timestamp() + 30 * 3600;
        {
            let store = Arc::new(Store::open(&db).unwrap());
            let mut a = alerts(&store, &rec, true);
            // Nothing to say: no forecast, or one that is not at risk.
            assert!(a.evaluate_runway(None, NOW).await.is_none());
            let mut fine = at_risk(Some(cycle), 3600);
            fine.at_risk = false;
            assert!(a.evaluate_runway(Some(&fine), NOW).await.is_none());
            // Under a day of history (a fresh install's first session): shown, never alerted,
            // and nothing recorded, so it can still alert once the rate is trustworthy.
            let mut young = at_risk(Some(cycle), 14 * 3600);
            young.low_confidence = true;
            assert!(a.evaluate_runway(Some(&young), NOW).await.is_none());
            assert!(rows(&store).is_empty());

            let n = a
                .evaluate_runway(Some(&at_risk(Some(cycle), 14 * 3600)), NOW)
                .await
                .unwrap();
            assert!(
                n.message.starts_with(
                    "At the current rate the pool runs out ~14h before the next reset ("
                ),
                "{}",
                n.message
            );
            assert_eq!(n.action, "open pooltime");
            // Same cycle, a different shortfall or a jittered resets_at: nothing new.
            for (c, short) in [
                (cycle, 20 * 3600),
                (cycle + 40, 14 * 3600),
                (cycle - 3000, 9 * 3600),
            ] {
                assert!(a
                    .evaluate_runway(Some(&at_risk(Some(c), short)), NOW)
                    .await
                    .is_none());
            }
            assert_eq!(rows(&store), vec![format!("pool:runway:{cycle}")]);
        }
        // After a restart the cycle is still remembered.
        let store = Arc::new(Store::open(&db).unwrap());
        let mut a = alerts(&store, &rec, true);
        assert!(a
            .evaluate_runway(Some(&at_risk(Some(cycle + 60), 14 * 3600)), NOW)
            .await
            .is_none());
        // The next cycle (an account reset) alerts again, once.
        let next = cycle + 2 * 86_400;
        let later = NOW + Duration::days(2);
        assert!(a
            .evaluate_runway(Some(&at_risk(Some(next), 8 * 3600)), later)
            .await
            .is_some());
        assert!(a
            .evaluate_runway(Some(&at_risk(Some(next), 8 * 3600)), later)
            .await
            .is_none());
        // No reset known: one `unknown` cycle.
        let mut out = at_risk(None, 0);
        out.state = "out";
        out.next_reset = None;
        out.short_by_secs = None;
        let n = a.evaluate_runway(Some(&out), later).await.unwrap();
        assert_eq!(n.message, "The pool is out of 7-day quota (no reset known)");
        assert!(a.evaluate_runway(Some(&out), later).await.is_none());
        assert_eq!(rec.sent().len(), 3);
        assert!(rows(&store).contains(&"pool:runway:unknown".to_string()));
    }
}
