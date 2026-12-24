//! What the assistant may spend on judge and compare runs, and on project summaries.
//!
//! Every profile has a daily cap on runs, and another on summaries: neither uses up
//! the other's. The pooled profile also has an allowance: a share of the pool's 7-day usage the
//! assistant's own runs (the pool attributes them to projects named [`WORK_DIR_NAME`], one for each work folder) may
//! use, and it pauses while the pool's capacity is low. A profile on its own account has the cap
//! only: pool figures are never applied to it.

use std::collections::BTreeMap;
use std::time::{Duration, Instant};

use axum::body::Body;
use axum::http::{header, HeaderValue, Method, Request};
use serde::Serialize;
use serde_json::Value;
use time::{Date, OffsetDateTime, UtcOffset};
use tower::ServiceExt;

use super::store::{Unread, UnreadWhy};
use crate::analytics::projects::is_named;
use crate::config::{AssistantCfg, ProfilePolicy};
use crate::fleet::agent::judge::WORK_DIR_NAME;
use crate::fleet::server::Pool;
use crate::fleet::view::pool::summarize;

/// How often the pool is asked for its figures.
const REFRESH_EVERY: Duration = Duration::from_secs(5 * 60);
/// The largest pool answer read.
const MAX_BODY: usize = 8 * 1024 * 1024;

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Allowance {
    Ok,
    /// Judge and compare runs are skipped. `why` is fixed text, never session text.
    Paused {
        why: String,
    },
}

/// Why a stall is not read while the budget is paused for `why`, and when it is tried next: once
/// the day turns, or at the next look for what the pool gives back at no known time.
pub fn unread(why: &str, now: OffsetDateTime, retry: Duration) -> Unread {
    let at = |t: OffsetDateTime| u64::try_from(t.unix_timestamp_nanos() / 1_000_000).ok();
    let why = [UnreadWhy::Limit, UnreadWhy::Allowance]
        .into_iter()
        .find(|w| w.words() == why)
        .unwrap_or(UnreadWhy::Capacity);
    let next_at = match why {
        UnreadWhy::Limit => {
            let tomorrow = now.to_offset(UtcOffset::UTC).date().next_day();
            tomorrow.and_then(|d| at(d.midnight().assume_utc()))
        }
        _ => at(now + retry),
    };
    Unread {
        why,
        next_at,
        last: false,
        failures: 0,
    }
}

#[derive(Clone, Debug, PartialEq, Serialize)]
pub struct BudgetView {
    pub profile: String,
    /// The assistant's share of the pool's 7-day usage, 0..1; `None` until read, and always
    /// for a profile that is not on the pool.
    pub used_share: Option<f64>,
    pub allowance: f64,
    pub runs_today: u32,
    pub cap: u32,
    pub summaries_today: u32,
    pub summary_cap: u32,
    /// `ok` or `paused`.
    pub state: String,
}

/// Whether a refresh is due at `now`, given when the last one was tried.
fn due(last: Option<Instant>, now: Instant) -> bool {
    last.is_none_or(|t| now.saturating_duration_since(t) >= REFRESH_EVERY)
}

fn utc_day(t: OffsetDateTime) -> Date {
    t.to_offset(UtcOffset::UTC).date()
}

/// What one read of the pool's management API gave; a part that failed is `None`.
#[derive(Default)]
struct Reading {
    projects: Option<Value>,
    status: Option<Value>,
    burn: Option<Value>,
}

/// `GET path` on the pool's management API, in process; the body when it answered with success.
async fn get(pool: &Pool, path: &str) -> Option<Value> {
    let req = Request::builder()
        .method(Method::GET)
        .uri(path)
        .header(header::HOST, HeaderValue::from_str(&pool.host).ok()?)
        .header(
            header::AUTHORIZATION,
            HeaderValue::from_str(&format!("Bearer {}", pool.mgmt_key)).ok()?,
        )
        .body(Body::empty())
        .ok()?;
    let resp = pool.router.clone().oneshot(req).await.ok()?;
    if !resp.status().is_success() {
        tracing::debug!(
            path,
            status = resp.status().as_u16(),
            "assistant budget: pool read failed"
        );
        return None;
    }
    let bytes = axum::body::to_bytes(resp.into_body(), MAX_BODY)
        .await
        .ok()?;
    serde_json::from_slice(&bytes).ok()
}

impl Reading {
    async fn of(pool: &Pool) -> Reading {
        Reading {
            projects: get(pool, "/api/v1/analytics/projects?range=7d").await,
            status: get(pool, "/api/v1/status").await,
            // As `pooltime view` reads it; without it the runway is left out.
            burn: get(pool, "/api/v1/analytics/burn?weeks=1").await,
        }
    }
}

/// How many runs one UTC day had.
#[derive(Clone, Copy, Debug, Default)]
pub(super) struct Daily {
    day: Option<Date>,
    runs: u32,
}

impl Daily {
    pub(super) fn ran(&mut self, now: OffsetDateTime) {
        let today = utc_day(now);
        if self.day != Some(today) {
            *self = Daily {
                day: Some(today),
                runs: 0,
            };
        }
        self.runs += 1;
    }

    pub(super) fn refund(&mut self, now: OffsetDateTime) {
        if self.day == Some(utc_day(now)) {
            self.runs = self.runs.saturating_sub(1);
        }
    }

    pub(super) fn on(&self, now: OffsetDateTime) -> u32 {
        if self.day == Some(utc_day(now)) {
            self.runs
        } else {
            0
        }
    }

    /// `"<julian day> <runs>"`, to keep in the store.
    pub(super) fn kept(&self) -> String {
        match self.day {
            Some(day) => format!("{} {}", day.to_julian_day(), self.runs),
            None => String::new(),
        }
    }

    /// What [`Daily::kept`] gave; `None` for anything else.
    pub(super) fn of(kept: &str) -> Option<Daily> {
        let mut parts = kept.split(' ');
        let day = parts.next()?.parse::<i32>().ok()?;
        let runs = parts.next()?.parse::<u32>().ok()?;
        let day = Date::from_julian_day(day).ok()?;
        parts.next().is_none().then_some(Daily {
            day: Some(day),
            runs,
        })
    }
}

/// One profile's budget.
#[derive(Clone, Debug)]
pub struct Budget {
    allowance: f64,
    cap: u32,
    used_share: Option<f64>,
    tight: bool,
    judged: Daily,
    summary_cap: u32,
    summaries: Daily,
    last_refresh: Option<Instant>,
}

impl Budget {
    pub fn new(allowance: f64, cap: u32) -> Budget {
        Budget {
            allowance,
            cap,
            used_share: None,
            tight: false,
            judged: Daily::default(),
            summary_cap: 0,
            summaries: Daily::default(),
            last_refresh: None,
        }
    }

    /// Take the assistant's share from an analytics `projects` answer. A document with no
    /// `projects` array leaves the last value; one without a line of the assistant's means 0.
    /// Every machine and profile has a work folder of its own, and each is a line.
    pub fn from_projects(&mut self, doc: &Value) {
        let Some(lines) = doc["projects"].as_array() else {
            return;
        };
        self.used_share = Some(
            lines
                .iter()
                .filter(|l| {
                    let of = |k: &str| l[k].as_str().unwrap_or_default();
                    is_named(of("project"), of("key"), WORK_DIR_NAME)
                })
                .filter_map(|l| l["share"].as_f64())
                .sum(),
        );
    }

    /// Whether the pool's capacity is low (the runway check of `pooltime view`'s pool line).
    pub fn from_burn_tight(&mut self, tight: bool) {
        self.tight = tight;
    }

    /// A judge or compare run happened at `now`. Returns the day's count, as [`Budget::count`]
    /// gives it for keeping.
    pub fn ran(&mut self, now: OffsetDateTime) -> String {
        self.judged.ran(now);
        self.count()
    }

    /// Give back a run counted at `now` that never went out (its command could not be queued).
    /// Returns the day's count, as [`Budget::count`] gives it.
    pub fn refund(&mut self, now: OffsetDateTime) -> String {
        self.judged.refund(now);
        self.count()
    }

    /// The day's run count, as `"<julian day> <runs>"`: what is kept in the store so a restart
    /// does not reset the cap ([`Budget::restore`]).
    pub fn count(&self) -> String {
        self.judged.kept()
    }

    /// The count [`Budget::count`] gave, kept from before a restart. Anything else is ignored.
    pub fn restore(&mut self, kept: &str) {
        if let Some(d) = Daily::of(kept) {
            self.judged = d;
        }
    }

    /// [`Budget::ran`] for a project summary.
    pub fn summarised(&mut self, now: OffsetDateTime) -> String {
        self.summaries.ran(now);
        self.summaries.kept()
    }

    /// [`Budget::refund`] for a project summary.
    pub fn refund_summary(&mut self, now: OffsetDateTime) -> String {
        self.summaries.refund(now);
        self.summaries.kept()
    }

    fn runs_on(&self, now: OffsetDateTime) -> u32 {
        self.judged.on(now)
    }

    /// Whether a judge or compare run may start at `now`.
    pub fn check(&self, now: OffsetDateTime) -> Allowance {
        self.check_of(self.runs_on(now), self.cap)
    }

    /// Whether a project summary may start at `now`: within the same allowance, by its own cap.
    pub fn check_summary(&self, now: OffsetDateTime) -> Allowance {
        self.check_of(self.summaries.on(now), self.summary_cap)
    }

    /// Whether the summaries left at `now` are for other projects: the last quarter of the cap
    /// is kept for those with fewer than three of their `own` today.
    pub(super) fn kept_for_others(&self, now: OffsetDateTime, own: u32) -> bool {
        let left = self.summary_cap.saturating_sub(self.summaries.on(now));
        own >= 3 && left <= self.summary_cap / 4
    }

    fn check_of(&self, runs: u32, cap: u32) -> Allowance {
        let why = if self.used_share.is_some_and(|s| s > self.allowance) {
            UnreadWhy::Allowance.words()
        } else if self.tight {
            UnreadWhy::Capacity.words()
        } else if runs >= cap {
            UnreadWhy::Limit.words()
        } else {
            return Allowance::Ok;
        };
        Allowance::Paused { why: why.into() }
    }

    pub fn view(&self, profile: &str, now: OffsetDateTime) -> BudgetView {
        BudgetView {
            profile: profile.to_string(),
            used_share: self.used_share,
            allowance: self.allowance,
            runs_today: self.runs_on(now),
            cap: self.cap,
            summaries_today: self.summaries.on(now),
            summary_cap: self.summary_cap,
            state: match self.check(now) {
                Allowance::Ok => "ok",
                Allowance::Paused { .. } => "paused",
            }
            .into(),
        }
    }

    /// Read the pool's figures, at most every five minutes. A part that fails to read keeps its
    /// last value; with no pool (a fleet server outside one) this does nothing.
    pub async fn refresh(&mut self, pool: Option<&Pool>) {
        self.refresh_at(Instant::now(), pool).await;
    }

    async fn refresh_at(&mut self, now: Instant, pool: Option<&Pool>) {
        let Some(pool) = pool else { return };
        if !due(self.last_refresh, now) {
            return;
        }
        self.last_refresh = Some(now);
        self.apply(&Reading::of(pool).await);
    }

    fn apply(&mut self, r: &Reading) {
        if let Some(doc) = &r.projects {
            self.from_projects(doc);
        }
        if let Some(status) = &r.status {
            let tight = summarize(status, r.burn.as_ref(), OffsetDateTime::now_utc())
                .map(|p| p.low())
                .unwrap_or(false);
            self.from_burn_tight(tight);
        }
    }
}

struct Slot {
    pooled: bool,
    budget: Budget,
}

/// One [`Budget`] per profile.
pub struct Budgets {
    allowance: f64,
    slots: BTreeMap<String, Slot>,
    last_refresh: Option<Instant>,
    /// Run counts kept from before a restart, by profile, for budgets not made yet.
    kept: BTreeMap<String, String>,
    /// The same of the project summaries.
    kept_summaries: BTreeMap<String, String>,
}

impl Budgets {
    pub fn new(cfg: &AssistantCfg) -> Budgets {
        Budgets {
            allowance: cfg.allowance,
            slots: BTreeMap::new(),
            last_refresh: None,
            kept: BTreeMap::new(),
            kept_summaries: BTreeMap::new(),
        }
    }

    /// [`Budgets::new`] with the run counts kept before a restart ([`Budget::count`]), by
    /// profile, and those of the project summaries.
    pub fn with_counts(
        cfg: &AssistantCfg,
        kept: BTreeMap<String, String>,
        kept_summaries: BTreeMap<String, String>,
    ) -> Budgets {
        Budgets {
            kept,
            kept_summaries,
            ..Budgets::new(cfg)
        }
    }

    /// The budget of `policy`'s profile, made on first use from the config's allowance and the
    /// policy's cap (and the day's run count kept from before a restart).
    pub fn for_profile(&mut self, policy: &ProfilePolicy) -> &mut Budget {
        let allowance = self.allowance;
        let (kept, summaries) = (&mut self.kept, &mut self.kept_summaries);
        let slot = self.slots.entry(policy.profile.clone()).or_insert_with(|| {
            let mut budget = Budget::new(allowance, policy.daily_judge_cap);
            if let Some(count) = kept.remove(&policy.profile) {
                budget.restore(&count);
            }
            if let Some(d) = summaries
                .remove(&policy.profile)
                .and_then(|k| Daily::of(&k))
            {
                budget.summaries = d;
            }
            Slot {
                pooled: policy.pooled,
                budget,
            }
        });
        slot.pooled = policy.pooled;
        slot.budget.cap = policy.daily_judge_cap;
        slot.budget.summary_cap = policy.daily_summary_cap;
        &mut slot.budget
    }

    pub fn views(&self, now: OffsetDateTime) -> Vec<BudgetView> {
        self.slots
            .iter()
            .map(|(profile, s)| s.budget.view(profile, now))
            .collect()
    }

    /// Read the pool's figures (once, at most every five minutes) and give them to the pooled
    /// profiles' budgets only; the others run on their own accounts and keep the cap alone.
    pub async fn refresh(&mut self, pool: Option<&Pool>) {
        self.refresh_at(Instant::now(), pool).await;
    }

    async fn refresh_at(&mut self, now: Instant, pool: Option<&Pool>) {
        let Some(pool) = pool else { return };
        if !self.slots.values().any(|s| s.pooled) || !due(self.last_refresh, now) {
            return;
        }
        self.last_refresh = Some(now);
        let reading = Reading::of(pool).await;
        for s in self.slots.values_mut().filter(|s| s.pooled) {
            s.budget.apply(&reading);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use crate::config::{AssistantCfg, ProfilePolicy};
    use crate::fleet::agent::judge::WORK_DIR_NAME;
    use crate::fleet::server::Pool;
    use serde_json::{json, Value};
    use std::sync::atomic::{AtomicUsize, Ordering};
    use std::sync::Arc;
    use std::time::{Duration, Instant};
    use time::macros::datetime;
    use time::OffsetDateTime;

    fn now() -> OffsetDateTime {
        datetime!(2026-12-16 10:00 UTC)
    }

    fn projects(share: f64) -> Value {
        json!({"projects": [
            {"project": "shop-app", "share": 0.5},
            {"project": WORK_DIR_NAME, "share": share},
            {"project": "homelab", "share": 0.1},
        ]})
    }

    fn policy(profile: &str, pooled: bool) -> ProfilePolicy {
        AssistantCfg::default().policy(Some(profile), pooled)
    }

    fn paused(a: &Allowance) -> bool {
        matches!(a, Allowance::Paused { .. })
    }

    #[test]
    fn a_days_count_is_restored_only_on_that_day() {
        let mut b = Budget::new(0.15, 2);
        b.ran(now());
        let kept = b.ran(now());
        assert_eq!(b.runs_on(now()), 2);
        let mut again = Budget::new(0.15, 2);
        again.restore(&kept);
        assert_eq!(again.runs_on(now()), 2);
        assert!(paused(&again.check(now())));
        // The next day starts from nothing.
        assert_eq!(again.runs_on(now() + time::Duration::days(1)), 0);
        // Garbage is ignored.
        for bad in ["", "x 1", "1 x", "2461390 1 9"] {
            let mut b = Budget::new(0.15, 2);
            b.restore(bad);
            assert_eq!(b.runs_on(now()), 0, "{bad:?}");
        }
        // Budgets made later pick up their profile's count.
        let mut all = Budgets::with_counts(
            &AssistantCfg::default(),
            [("default".to_string(), kept)].into(),
            BTreeMap::new(),
        );
        assert_eq!(all.for_profile(&policy("default", true)).runs_on(now()), 2);
        assert_eq!(
            all.for_profile(&policy("claude-work", false))
                .runs_on(now()),
            0
        );
    }

    #[test]
    fn summaries_have_their_own_cap_and_leave_the_judge_cap_alone() {
        let policy = ProfilePolicy {
            daily_judge_cap: 1,
            daily_summary_cap: 2,
            ..policy("default", true)
        };
        let mut all = Budgets::new(&AssistantCfg::default());
        let b = all.for_profile(&policy);
        b.summarised(now());
        assert_eq!(b.check_summary(now()), Allowance::Ok);
        let kept = b.summarised(now());
        assert!(paused(&b.check_summary(now())));
        assert_eq!(b.check(now()), Allowance::Ok, "the judge still runs");
        let v = b.view("default", now());
        assert_eq!((v.runs_today, v.summaries_today, v.summary_cap), (0, 2, 2));
        assert_eq!(v.state, "ok");
        // The other way round too.
        b.refund_summary(now());
        b.ran(now());
        assert!(paused(&b.check(now())));
        assert_eq!(b.check_summary(now()), Allowance::Ok);
        // The allowance holds for both, and the next day starts from nothing.
        b.from_projects(&projects(0.9));
        assert!(paused(&b.check_summary(now())));
        b.from_projects(&projects(0.0));
        // Kept over a restart.
        let kept = [("default".to_string(), kept)].into();
        let mut all = Budgets::with_counts(&AssistantCfg::default(), BTreeMap::new(), kept);
        let b = all.for_profile(&policy);
        assert!(paused(&b.check_summary(now())));
        assert_eq!(b.check(now()), Allowance::Ok);
        let tomorrow = now() + time::Duration::days(1);
        assert_eq!(b.check_summary(tomorrow), Allowance::Ok);
    }

    #[test]
    fn the_last_summaries_of_a_day_are_for_projects_that_had_few() {
        let mut b = Budget::new(0.15, 1);
        b.summary_cap = 8;
        for _ in 0..5 {
            b.summarised(now());
        }
        assert!(!b.kept_for_others(now(), 5));
        b.summarised(now());
        assert!(b.kept_for_others(now(), 3));
        assert!(!b.kept_for_others(now(), 2));
        assert_eq!(b.check_summary(now()), Allowance::Ok);
    }

    #[test]
    fn a_refund_gives_the_run_back_the_same_day_only() {
        let mut b = Budget::new(0.15, 1);
        b.ran(now());
        assert!(paused(&b.check(now())));
        b.refund(now());
        assert_eq!(b.check(now()), Allowance::Ok);
        b.refund(now());
        assert_eq!(b.view("p", now()).runs_today, 0, "never below zero");
        b.ran(now());
        let tomorrow = now() + time::Duration::days(1);
        b.refund(tomorrow);
        assert_eq!(b.view("p", now()).runs_today, 1, "yesterday's count stays");
    }

    #[test]
    fn under_allowance_is_ok() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.10));
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[test]
    fn over_allowance_pauses() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.16));
        assert!(paused(&b.check(now())));
    }

    #[test]
    fn equal_to_allowance_is_ok() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.15));
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[test]
    fn tight_pool_pauses() {
        let mut b = Budget::new(0.15, 100);
        b.from_burn_tight(true);
        assert!(paused(&b.check(now())));
        b.from_burn_tight(false);
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[test]
    fn daily_cap_applies_and_resets() {
        let mut b = Budget::new(0.15, 2);
        b.ran(now());
        b.ran(now());
        assert!(paused(&b.check(now())));
        assert_eq!(b.check(now() + time::Duration::days(1)), Allowance::Ok);
    }

    #[test]
    fn a_run_on_a_new_day_restarts_the_count() {
        let mut b = Budget::new(0.15, 3);
        b.ran(now());
        b.ran(now());
        let tomorrow = now() + time::Duration::days(1);
        b.ran(tomorrow);
        assert_eq!(b.view("acct-a", tomorrow).runs_today, 1);
        assert_eq!(b.view("acct-a", now()).runs_today, 0);
    }

    #[test]
    fn the_day_is_utc() {
        let mut b = Budget::new(0.15, 1);
        b.ran(datetime!(2026-12-16 23:30 -5));
        // 23:30 at -05:00 is already 04:30 UTC on the 17th.
        assert!(paused(&b.check(datetime!(2026-12-17 01:00 UTC))));
        assert_eq!(b.check(datetime!(2026-12-18 00:00 UTC)), Allowance::Ok);
    }

    #[test]
    fn why_names_the_reason_and_nothing_else() {
        let why = |a: Allowance| match a {
            Allowance::Paused { why } => why,
            Allowance::Ok => panic!("expected paused"),
        };
        let mut over = Budget::new(0.15, 100);
        over.from_projects(&projects(0.4));
        assert_eq!(why(over.check(now())), "over the pool allowance");
        let mut tight = Budget::new(0.15, 100);
        tight.from_burn_tight(true);
        assert_eq!(why(tight.check(now())), "pool capacity is low");
        let mut capped = Budget::new(0.15, 1);
        capped.ran(now());
        assert_eq!(why(capped.check(now())), "daily run cap reached");
    }

    #[test]
    fn project_line_is_found_by_name() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.2));
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.2));
    }

    /// The document as analytics writes it, for work folders on two machines and a project of the
    /// owner's whose name starts alike.
    #[test]
    fn every_work_folder_counts_and_a_like_name_does_not() {
        use crate::analytics::projects::{compute, Range};
        use crate::store::projects::UsageRow;
        let row = |project: &str, hash: &str, tokens: i64| UsageRow {
            ts: 1_000,
            input_tokens: tokens,
            project: Some(project.into()),
            path_hash: Some(hash.into()),
            ..UsageRow::default()
        };
        let share = |rows: &[UsageRow]| {
            let report = compute(rows, &BTreeMap::new(), Range::Week, 2_000);
            let mut b = Budget::new(0.15, 100);
            b.from_projects(&serde_json::to_value(report).unwrap());
            (b.used_share.unwrap(), paused(&b.check(now())))
        };
        let like = format!("{WORK_DIR_NAME} (notes)");
        let (used, over) = share(&[
            row(WORK_DIR_NAME, "5ed7aa", 10),
            row(WORK_DIR_NAME, "3ee8bb", 15),
            row(&like, "9999cc", 50),
            row("shop-app", "1234dd", 25),
        ]);
        assert!((used - 0.25).abs() < 1e-9 && over, "{used}");
        let one = share(&[
            row(WORK_DIR_NAME, "5ed7aa", 10),
            row("shop-app", "1234dd", 90),
        ]);
        assert_eq!(one, (0.1, false));
        assert_eq!(share(&[row(&like, "9999cc", 50)]), (0.0, false));
    }

    #[test]
    fn no_project_line_means_zero() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.4));
        b.from_projects(&json!({"projects": [{"project": "shop-app", "share": 0.9}]}));
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.0));
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[test]
    fn an_unparseable_doc_keeps_the_last_values() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.3));
        b.from_projects(&json!({"error": "nope"}));
        b.from_projects(&json!({"projects": "not a list"}));
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.3));
        assert!(paused(&b.check(now())));
    }

    #[test]
    fn a_fresh_budget_has_no_figure_and_is_ok() {
        let b = Budget::new(0.15, 100);
        let v = b.view("acct-a", now());
        assert_eq!((v.used_share, v.runs_today, v.cap), (None, 0, 100));
        assert_eq!(v.state, "ok");
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[test]
    fn view_reports_paused_and_serializes() {
        let mut b = Budget::new(0.15, 100);
        b.from_projects(&projects(0.2));
        let v = serde_json::to_value(b.view("acct-a", now())).unwrap();
        assert_eq!(v["profile"], "acct-a");
        assert_eq!(v["state"], "paused");
        assert_eq!(v["allowance"], 0.15);
        assert_eq!(v["cap"], 100);
    }

    #[test]
    fn profiles_have_separate_budgets() {
        let cfg = AssistantCfg::default();
        let mut budgets = Budgets::new(&cfg);
        let pooled = policy("acct-a", true);
        let own = policy("claude-work", false);
        // The pooled profile is over its share of the pool.
        budgets.for_profile(&pooled).from_projects(&projects(0.4));
        budgets.for_profile(&pooled).from_burn_tight(true);
        assert!(paused(&budgets.for_profile(&pooled).check(now())));
        // The profile on its own account is not affected, and its runs don't count toward the pooled cap.
        for _ in 0..3 {
            budgets.for_profile(&own).ran(now());
        }
        assert_eq!(budgets.for_profile(&own).check(now()), Allowance::Ok);
        assert_eq!(
            budgets
                .for_profile(&pooled)
                .view("acct-a", now())
                .runs_today,
            0
        );
        let views = budgets.views(now());
        assert_eq!(views.len(), 2);
        let own_view = views.iter().find(|v| v.profile == "claude-work").unwrap();
        assert_eq!(own_view.used_share, None);
        assert_eq!(own_view.runs_today, 3);
        assert_eq!(own_view.state, "ok");
    }

    #[test]
    fn new_budgets_take_the_config_allowance_and_the_profiles_cap() {
        let cfg = AssistantCfg {
            allowance: 0.25,
            ..AssistantCfg::default()
        };
        let mut budgets = Budgets::new(&cfg);
        let mut p = policy("claude-work", false);
        p.daily_judge_cap = 7;
        let v = budgets.for_profile(&p).view("claude-work", now());
        assert_eq!((v.allowance, v.cap), (0.25, 7));
    }

    #[test]
    fn the_refresh_waits_five_minutes() {
        let t = Instant::now();
        assert!(due(None, t));
        assert!(!due(Some(t), t + Duration::from_secs(299)));
        assert!(due(Some(t), t + Duration::from_secs(300)));
    }

    /// A pool whose management API answers from fixed documents, counting the requests it gets.
    fn pool(
        projects: Option<Value>,
        status: Option<Value>,
        burn: Option<Value>,
    ) -> (Pool, Arc<AtomicUsize>) {
        use axum::http::{HeaderMap, StatusCode};
        use axum::routing::get;
        use axum::{Json, Router};
        let hits = Arc::new(AtomicUsize::new(0));
        fn serve(
            hits: &Arc<AtomicUsize>,
            doc: Option<Value>,
        ) -> impl Fn(HeaderMap) -> std::future::Ready<Result<Json<Value>, StatusCode>> + Clone
        {
            let hits = hits.clone();
            move |h: HeaderMap| {
                hits.fetch_add(1, Ordering::SeqCst);
                let authed = h.get("authorization").and_then(|v| v.to_str().ok())
                    == Some("Bearer mgmt-test-key")
                    && h.get("host").and_then(|v| v.to_str().ok()) == Some("pool.test");
                std::future::ready(match (authed, doc.clone()) {
                    (true, Some(d)) => Ok(Json(d)),
                    (false, _) => Err(StatusCode::UNAUTHORIZED),
                    (_, None) => Err(StatusCode::INTERNAL_SERVER_ERROR),
                })
            }
        }
        let router = Router::new()
            .route("/api/v1/analytics/projects", get(serve(&hits, projects)))
            .route("/api/v1/status", get(serve(&hits, status)))
            .route("/api/v1/analytics/burn", get(serve(&hits, burn)));
        (
            Pool {
                router,
                mgmt_key: "mgmt-test-key".into(),
                host: "pool.test".into(),
                mcp_key: None,
                mcp_full: false,
            },
            hits,
        )
    }

    fn healthy() -> Value {
        json!({"accounts": [{"status": "ready"}]})
    }
    fn exhausted() -> Value {
        json!({"accounts": [{"status": "rate_limited"}]})
    }

    #[tokio::test]
    async fn refresh_reads_the_pool_and_throttles() {
        let (pool, hits) = pool(Some(projects(0.3)), Some(healthy()), Some(json!({})));
        let mut b = Budget::new(0.15, 100);
        let t = Instant::now();
        b.refresh_at(t, Some(&pool)).await;
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.3));
        assert_eq!(hits.load(Ordering::SeqCst), 3);
        b.refresh_at(t + Duration::from_secs(60), Some(&pool)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 3, "inside the 5 minutes");
        b.refresh_at(t + Duration::from_secs(301), Some(&pool))
            .await;
        assert_eq!(hits.load(Ordering::SeqCst), 6);
    }

    #[tokio::test]
    async fn refresh_without_a_pool_does_nothing() {
        let mut b = Budget::new(0.15, 100);
        b.refresh(None).await;
        assert_eq!(b.view("acct-a", now()).used_share, None);
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[tokio::test]
    async fn refresh_failures_keep_the_last_values() {
        let (good, _) = pool(Some(projects(0.3)), Some(exhausted()), Some(json!({})));
        let mut b = Budget::new(0.15, 100);
        let t = Instant::now();
        b.refresh_at(t, Some(&good)).await;
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.3));
        assert!(paused(&b.check(now())));
        // Every route now fails: the figures stay.
        let (bad, _) = pool(None, None, None);
        b.refresh_at(t + Duration::from_secs(400), Some(&bad)).await;
        assert_eq!(b.view("acct-a", now()).used_share, Some(0.3));
        assert!(paused(&b.check(now())));
    }

    #[tokio::test]
    async fn a_wrong_key_changes_nothing() {
        let (mut p, _) = pool(Some(projects(0.3)), Some(exhausted()), None);
        p.mgmt_key = "other".into();
        let mut b = Budget::new(0.15, 100);
        b.refresh_at(Instant::now(), Some(&p)).await;
        assert_eq!(b.view("acct-a", now()).used_share, None);
        assert_eq!(b.check(now()), Allowance::Ok);
    }

    #[tokio::test]
    async fn a_failed_burn_still_gives_tightness_from_the_status() {
        let (p, _) = pool(Some(projects(0.0)), Some(exhausted()), None);
        let mut b = Budget::new(0.15, 100);
        b.refresh_at(Instant::now(), Some(&p)).await;
        assert_eq!(
            b.check(now()),
            Allowance::Paused {
                why: "pool capacity is low".into()
            }
        );
    }

    #[tokio::test]
    async fn only_pooled_budgets_get_pool_figures() {
        let (p, hits) = pool(Some(projects(0.4)), Some(exhausted()), Some(json!({})));
        let cfg = AssistantCfg::default();
        let mut budgets = Budgets::new(&cfg);
        let a = policy("acct-a", true);
        let b2 = policy("acct-b", true);
        let own = policy("claude-work", false);
        budgets.for_profile(&a);
        budgets.for_profile(&b2);
        budgets.for_profile(&own);
        budgets.refresh(Some(&p)).await;
        assert_eq!(hits.load(Ordering::SeqCst), 3, "one read for all budgets");
        let views = budgets.views(now());
        for v in &views {
            if v.profile == "claude-work" {
                assert_eq!((v.used_share, v.state.as_str()), (None, "ok"));
            } else {
                assert_eq!((v.used_share, v.state.as_str()), (Some(0.4), "paused"));
            }
        }
        assert_eq!(budgets.for_profile(&own).check(now()), Allowance::Ok);
    }

    #[tokio::test]
    async fn budgets_without_a_pool_do_nothing() {
        let cfg = AssistantCfg::default();
        let mut budgets = Budgets::new(&cfg);
        budgets.for_profile(&policy("acct-a", true));
        budgets.refresh(None).await;
        assert_eq!(budgets.views(now())[0].used_share, None);
    }
}
