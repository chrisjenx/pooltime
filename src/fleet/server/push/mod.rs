//! Remote push notifications (`[fleet.push]`): when a session starts needing input or finishes,
//! the fleet server sends a Firebase Cloud Messaging push to every device views registered.
//! Each owner uses their own Firebase project (`docs/push.md`). Logs carry counts and outcomes
//! only: never device tokens, access tokens or the service account.

pub mod fcm;
pub mod remind;
pub mod watch;

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::fcm::{Fcm, Outcome};
use self::remind::{Reminders, Wait};
use self::watch::{Detector, Limiter, Transition};
use super::auth::FleetAuth;
pub use super::auth::PushToken;
use super::FleetState;
use crate::config::{AndroidPushCfg, PushCfg, PushEvent};
use crate::fleet::proto::Snapshot;

/// `GET /fleet/v1/push`: whether this server sends pushes and how a view's app sets them up.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct PushConfigView {
    /// Pushes are on and the service account loaded.
    pub enabled: bool,
    pub events: Vec<PushEvent>,
    pub android: Option<AndroidPushCfg>,
    /// Devices this view has registered.
    pub registered: usize,
    /// Devices all views have registered together: how many a push reaches. Lets a notifier
    /// (the Slack plugin, under its own internal view) tell whether the owner's phone already
    /// gets an event. A count only.
    #[serde(default)]
    pub devices: usize,
}

/// The longest session name a push shows.
const NAME_MAX: usize = 60;

/// The push configuration of a fleet server and, when it is on and its service account loaded,
/// the sender.
pub struct Push {
    pub cfg: PushCfg,
    fcm: Option<Arc<Fcm>>,
}

impl Push {
    /// Off when `cfg` says so; with one clear warning (and off) when the service account is
    /// missing or broken, so the fleet server runs on without pushes.
    pub fn from_cfg(cfg: &PushCfg) -> Push {
        let fcm = if cfg.enabled {
            match load(cfg) {
                Ok(f) => {
                    tracing::info!(events = cfg.events.len(), "fleet push notifications on");
                    Some(Arc::new(f))
                }
                Err(e) => {
                    tracing::warn!(
                        error = %format!("{e:#}"),
                        "fleet push notifications are off: fix [fleet.push] service_account"
                    );
                    None
                }
            }
        } else {
            None
        };
        Push {
            cfg: cfg.clone(),
            fcm,
        }
    }

    pub fn active(&self) -> bool {
        self.fcm.is_some()
    }
}

/// The sender for `cfg`, or why there is none (in words).
pub fn load(cfg: &PushCfg) -> anyhow::Result<Fcm> {
    if !cfg.enabled {
        anyhow::bail!("push notifications are disabled: set enabled = true under [fleet.push]");
    }
    let Some(path) = cfg.service_account.as_ref() else {
        anyhow::bail!(
            "no service account: set service_account = \"/path/to/service-account.json\" under \
             [fleet.push]"
        );
    };
    let path = crate::fleet::agent::config::expand_home(&path.to_string_lossy());
    Fcm::load(&path, &cfg.endpoint)
}

/// What kind of notification a push is. Each is an Android notification channel (so its sound
/// and importance can be changed in the system settings), an FCM delivery priority, an APNs
/// interruption level, and the group (Android) or thread (iOS) its notifications stack in.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// "Needs you": a session asks a question or waits for approval.
    NeedsInput,
    /// A session still waits some minutes later.
    Reminder,
    /// A session finished: quiet, in the shade only.
    Finished,
    /// Tests and errors.
    System,
}

impl Category {
    pub fn of(event: PushEvent) -> Category {
        match event {
            PushEvent::NeedsInput => Category::NeedsInput,
            PushEvent::Reminder => Category::Reminder,
            PushEvent::Finished => Category::Finished,
        }
    }

    /// The group (`data.group`) and APNs `thread-id` its notifications stack under.
    pub fn key(&self) -> &'static str {
        match self {
            Category::NeedsInput => "needs_input",
            Category::Reminder => "reminder",
            Category::Finished => "finished",
            Category::System => "system",
        }
    }

    /// The Android notification channel the app creates for it (`waiting` predates categories).
    pub fn channel(&self) -> &'static str {
        match self {
            Category::NeedsInput => "waiting",
            Category::Reminder => "reminders",
            Category::Finished => "finished",
            Category::System => "system",
        }
    }

    /// FCM's Android delivery priority: `high` wakes the device for it.
    pub fn android_priority(&self) -> &'static str {
        match self {
            Category::NeedsInput | Category::Reminder => "high",
            Category::Finished | Category::System => "normal",
        }
    }

    /// The APNs `interruption-level`. `time-sensitive` would need an entitlement the app does not
    /// have, so the loud ones are `active`.
    pub fn apns_level(&self) -> &'static str {
        match self {
            Category::Finished => "passive",
            _ => "active",
        }
    }

    /// Whether it plays a sound.
    fn sound(&self) -> bool {
        *self != Category::Finished
    }
}

/// The reminder intervals the app offers, in minutes.
pub const REMINDER_MINUTES: [u32; 5] = [5, 10, 15, 30, 60];
/// At most this many reminders per wait.
pub const MAX_REMINDERS: u32 = 3;

/// A device's notification settings, as its app sends them with its registration. A device that
/// registered without any (an app from before categories) has none: it is "legacy".
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct PushPrefs {
    pub needs_input: bool,
    pub finished: bool,
    pub reminders: bool,
    /// Minutes between reminders: one of [`REMINDER_MINUTES`].
    pub reminder_minutes: u32,
}

impl Default for PushPrefs {
    fn default() -> Self {
        PushPrefs {
            needs_input: true,
            finished: true,
            reminders: true,
            reminder_minutes: 15,
        }
    }
}

impl PushPrefs {
    /// With `reminder_minutes` moved up to the nearest offered interval (at most the longest).
    pub fn clamped(self) -> PushPrefs {
        let max = REMINDER_MINUTES[REMINDER_MINUTES.len() - 1];
        let m = REMINDER_MINUTES
            .into_iter()
            .find(|m| *m >= self.reminder_minutes)
            .unwrap_or(max);
        PushPrefs {
            reminder_minutes: m,
            ..self
        }
    }

    /// The reminder interval, or `None` when reminders are off.
    pub fn reminder_every(&self) -> Option<Duration> {
        self.reminders
            .then(|| Duration::from_secs(u64::from(self.clamped().reminder_minutes) * 60))
    }
}

impl PushToken {
    /// Whether this device wants notices of category `c`. A legacy device gets what every device
    /// got before categories: needs input, finished and tests, and no reminders.
    pub fn wants(&self, c: Category) -> bool {
        match (self.prefs, c) {
            (_, Category::System) => true,
            (None, Category::Reminder) => false,
            (None, _) => true,
            (Some(p), Category::NeedsInput) => p.needs_input,
            (Some(p), Category::Finished) => p.finished,
            // Reminders are of what Needs you announces: off with it.
            (Some(p), Category::Reminder) => p.reminders && p.needs_input,
        }
    }
}

/// One notification, before it is addressed to a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// `data.event`: `needs_input`, `reminder`, `finished` or `test`.
    pub event: String,
    pub category: Category,
    pub session: Option<String>,
}

/// How many distinct Claude Code profiles the snapshot's sessions span (sessions from old agents,
/// which carry none, don't count).
pub fn profile_count(snap: &Snapshot) -> usize {
    snap.sessions
        .iter()
        .filter_map(|s| s.info.profile.as_deref())
        .collect::<std::collections::BTreeSet<_>>()
        .len()
}

impl Notice {
    /// The notice for `t`: generic wording unless `include_names`, never transcript text. With
    /// names, and when the fleet's sessions span `profiles` ≥ 2 profiles, the body starts with
    /// the session's profile label ("Work · …").
    pub fn of(t: &Transition, include_names: bool, profiles: usize) -> Notice {
        let body = match (include_names, t.event) {
            (false, PushEvent::NeedsInput) => "A session needs your input".to_string(),
            (false, PushEvent::Finished) => "A session finished".to_string(),
            (false, PushEvent::Reminder) => "A session still needs your input".to_string(),
            (true, event) => {
                let mut name: String = t.name.chars().take(NAME_MAX).collect();
                if t.name.chars().count() > NAME_MAX {
                    name.pop();
                    name.push('…');
                }
                let text = match event {
                    PushEvent::NeedsInput => format!("{name} needs your input"),
                    PushEvent::Finished => format!("{name} finished"),
                    PushEvent::Reminder => format!("{name} still needs your input"),
                };
                match t.profile_label.as_deref().filter(|_| profiles >= 2) {
                    Some(label) => format!("{label} · {text}"),
                    None => text,
                }
            }
        };
        Notice {
            title: "pooltime".into(),
            body,
            event: t.event.as_str().into(),
            category: Category::of(t.event),
            session: Some(t.session_id.clone()),
        }
    }

    pub fn test() -> Notice {
        Notice {
            title: "pooltime".into(),
            body: "pooltime test notification".into(),
            event: "test".into(),
            category: Category::System,
            session: None,
        }
    }

    /// The FCM `Message` for device `token`. A `legacy` device (an app from before categories,
    /// which registered without notification settings) has only the `waiting` channel: it gets
    /// every notice there, at high priority, as before.
    pub fn message(&self, token: &str, legacy: bool) -> Value {
        let mut data = json!({ "event": self.event });
        let c = self.category;
        let (channel, priority) = if legacy {
            ("waiting", "high")
        } else {
            (c.channel(), c.android_priority())
        };
        let mut android =
            json!({ "priority": priority, "notification": { "channel_id": channel } });
        let mut aps = json!({});
        if legacy || c.sound() {
            aps["sound"] = json!("default");
        }
        if !legacy {
            data["group"] = json!(c.key());
            aps["thread-id"] = json!(c.key());
            aps["interruption-level"] = json!(c.apns_level());
        }
        let mut apns = json!({ "payload": { "aps": aps } });
        if let Some(id) = &self.session {
            data["session"] = json!(id);
            data["url"] = json!(format!("pooltime://session/{id}"));
            android["collapse_key"] = json!(id);
            android["notification"]["tag"] = json!(id);
            let collapse: String = id.chars().take(64).collect();
            apns["headers"] = json!({ "apns-collapse-id": collapse });
            if legacy {
                apns["payload"]["aps"]["thread-id"] = json!(id);
            }
        }
        json!({
            "token": token,
            "notification": { "title": self.title, "body": self.body },
            "data": data,
            "android": android,
            "apns": apns,
        })
    }
}

/// What a batch of sends came to.
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Tally {
    pub sent: usize,
    /// Tokens FCM called unregistered or invalid, now forgotten.
    pub dropped: usize,
    pub failed: usize,
    /// Not sent: rate limited, or FCM asked to back off.
    pub skipped: usize,
}

impl std::fmt::Display for Tally {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "sent {}", self.sent)?;
        if self.dropped > 0 {
            let s = if self.dropped == 1 { "" } else { "s" };
            write!(f, ", dropped {} unregistered token{s}", self.dropped)?;
        }
        if self.failed > 0 {
            write!(f, ", {} failed", self.failed)?;
        }
        if self.skipped > 0 {
            write!(f, ", {} skipped", self.skipped)?;
        }
        Ok(())
    }
}

/// After a 429 or 5xx (with no Retry-After) the sender waits this long, doubling up to the cap.
const BACKOFF_MIN: Duration = Duration::from_secs(10);
const BACKOFF_MAX: Duration = Duration::from_secs(600);

/// Sends notices: no retry storms (a 429 or 5xx pauses all sends for Retry-After, else an
/// exponential backoff), tokens FCM rejects are forgotten.
pub struct Dispatcher {
    fcm: Arc<Fcm>,
    until: Option<Instant>,
    step: Duration,
    /// The last failure logged: the same one again (a configuration error, every send) is not.
    last_failure: Option<String>,
}

impl Dispatcher {
    pub fn new(fcm: Arc<Fcm>) -> Dispatcher {
        Dispatcher {
            fcm,
            until: None,
            step: Duration::ZERO,
            last_failure: None,
        }
    }

    fn backing_off(&self) -> bool {
        self.until.is_some_and(|u| Instant::now() < u)
    }

    /// Send `notice` to one device and handle the answer.
    pub async fn send(&mut self, auth: &FleetAuth, notice: &Notice, device: &PushToken) -> Outcome {
        let outcome = self
            .fcm
            .send(&notice.message(&device.token, device.prefs.is_none()))
            .await;
        match &outcome {
            Outcome::Sent => {
                self.step = Duration::ZERO;
                self.last_failure = None;
            }
            Outcome::Unregistered => {
                if let Err(e) = auth.push_drop(&device.token) {
                    tracing::warn!(error = %e, "could not forget an unregistered push token");
                }
            }
            Outcome::RetryLater(after) => {
                let wait = match after {
                    Some(d) => *d,
                    None => {
                        self.step = (self.step * 2).clamp(BACKOFF_MIN, BACKOFF_MAX);
                        self.step
                    }
                };
                self.until = Some(Instant::now() + wait);
                tracing::warn!(
                    wait_s = wait.as_secs(),
                    "fcm asked to back off; pushes paused"
                );
            }
            Outcome::Failed(why) => {
                if self.last_failure.as_deref() != Some(why) {
                    tracing::warn!(error = %why, "push failed");
                    self.last_failure = Some(why.clone());
                }
            }
        }
        outcome
    }
}

fn count(t: &mut Tally, o: &Outcome) {
    match o {
        Outcome::Sent => t.sent += 1,
        Outcome::Unregistered => t.dropped += 1,
        Outcome::RetryLater(_) => t.skipped += 1,
        Outcome::Failed(_) => t.failed += 1,
    }
}

/// `pooltime server push-test`: a test notification to every device of view `name`.
pub async fn send_test(cfg: &PushCfg, auth: &FleetAuth, name: &str) -> anyhow::Result<Tally> {
    if let Some(p) = cfg.service_account.as_ref() {
        let p = crate::fleet::agent::config::expand_home(&p.to_string_lossy());
        if fcm::loose_permissions(&p) {
            eprintln!(
                "warning: {} is readable by group or others; chmod 600 it",
                p.display()
            );
        }
    }
    // Reading the key file is blocking I/O.
    let cfg_owned = cfg.clone();
    let fcm = Arc::new(tokio::task::spawn_blocking(move || load(&cfg_owned)).await??);
    let devices = auth.push_tokens(Some(name))?;
    if devices.is_empty() {
        anyhow::bail!(
            "{name} has no registered devices: open the app's Settings > Notifications to \
             register this phone"
        );
    }
    let mut d = Dispatcher::new(fcm);
    let notice = Notice::test();
    let mut tally = Tally::default();
    for device in &devices {
        if d.backing_off() {
            tally.skipped += 1;
            continue;
        }
        let o = d.send(auth, &notice, device).await;
        count(&mut tally, &o);
    }
    Ok(tally)
}

/// Watch `state`'s sessions and push their transitions, while `state` lives. Nothing when pushes
/// are off.
pub fn spawn(state: &Arc<FleetState>) {
    let Some(fcm) = state.push.fcm.clone() else {
        return;
    };
    let weak: Weak<FleetState> = Arc::downgrade(state);
    let mut changed = state.changed.subscribe();
    let cfg = state.push.cfg.clone();
    tokio::spawn(async move {
        let mut detector = Detector::default();
        let mut reminders = Reminders::default();
        let mut limiter = Limiter::new(cfg.min_interval);
        let mut dispatcher = Dispatcher::new(fcm);
        loop {
            {
                let Some(state) = weak.upgrade() else { return };
                let snap = state.snapshot();
                let transitions: Vec<Transition> = detector
                    .next(&snap, Instant::now())
                    .into_iter()
                    .filter(|t| cfg.events.contains(&t.event))
                    .collect();
                if !transitions.is_empty() {
                    let tally = deliver(
                        &state.auth,
                        &cfg,
                        &transitions,
                        profile_count(&snap),
                        &mut limiter,
                        &mut dispatcher,
                    )
                    .await;
                    tracing::info!(
                        transitions = transitions.len(),
                        sent = tally.sent,
                        dropped = tally.dropped,
                        failed = tally.failed,
                        skipped = tally.skipped,
                        "fleet push"
                    );
                }
                // Reminders follow `needs_input`: without it there is nothing to remind of.
                if cfg.events.contains(&PushEvent::NeedsInput) && !detector.waits().is_empty() {
                    let tally = remind(
                        &state.auth,
                        &cfg,
                        detector.waits(),
                        &mut reminders,
                        profile_count(&snap),
                        &mut limiter,
                        &mut dispatcher,
                    )
                    .await;
                    if tally != Tally::default() {
                        tracing::info!(
                            sent = tally.sent,
                            dropped = tally.dropped,
                            failed = tally.failed,
                            skipped = tally.skipped,
                            "fleet push reminders"
                        );
                    }
                }
            }
            // As `/events`: each change, and a tick for staleness.
            tokio::select! {
                r = changed.changed() => if r.is_err() { return },
                _ = tokio::time::sleep(Duration::from_secs(1)) => {}
            }
            tokio::time::sleep(Duration::from_millis(250)).await;
        }
    });
}

/// Send the reminders that are due for `waits` (each with its reminder transition).
async fn remind(
    auth: &FleetAuth,
    cfg: &PushCfg,
    waits: &[(Wait, Transition)],
    reminders: &mut Reminders,
    profiles: usize,
    limiter: &mut Limiter,
    dispatcher: &mut Dispatcher,
) -> Tally {
    let mut tally = Tally::default();
    let devices = match auth.push_tokens(None) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            return tally;
        }
    };
    let only: Vec<Wait> = waits.iter().map(|(w, _)| w.clone()).collect();
    for due in reminders.due(Instant::now(), &only, &devices) {
        let (Some(device), Some((_, t))) = (
            devices.iter().find(|d| d.token == due.token),
            waits.iter().find(|(w, _)| w.session_id == due.session_id),
        ) else {
            continue;
        };
        // Reminders wait out a backoff and a device's full cap, but do not count toward that cap:
        // it stays for new questions. Held back, a reminder is due again on the next tick.
        if dispatcher.backing_off() || limiter.full(&due.token, Instant::now()) {
            tally.skipped += 1;
            continue;
        }
        let notice = Notice::of(t, cfg.include_names, profiles);
        let o = dispatcher.send(auth, &notice, device).await;
        reminders.sent(&due);
        if o == Outcome::Unregistered {
            limiter.forget(&due.token);
        }
        count(&mut tally, &o);
    }
    tally
}

async fn deliver(
    auth: &FleetAuth,
    cfg: &PushCfg,
    transitions: &[Transition],
    profiles: usize,
    limiter: &mut Limiter,
    dispatcher: &mut Dispatcher,
) -> Tally {
    let mut tally = Tally::default();
    let mut devices = match auth.push_tokens(None) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            return tally;
        }
    };
    for t in transitions {
        let notice = Notice::of(t, cfg.include_names, profiles);
        let mut gone = Vec::new();
        for (i, device) in devices.iter().enumerate() {
            if !device.wants(notice.category) {
                continue;
            }
            if dispatcher.backing_off()
                || !limiter.allow(&device.token, &t.session_id, t.event, Instant::now())
            {
                tally.skipped += 1;
                continue;
            }
            let o = dispatcher.send(auth, &notice, device).await;
            if o == Outcome::Unregistered {
                limiter.forget(&device.token);
                gone.push(i);
            }
            count(&mut tally, &o);
        }
        for i in gone.into_iter().rev() {
            devices.remove(i);
        }
    }
    tally
}

#[cfg(test)]
mod tests {
    use super::*;

    fn transition(event: PushEvent, name: &str) -> Transition {
        Transition {
            session_id: "a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c".into(),
            name: name.into(),
            event,
            profile_label: None,
        }
    }

    fn labelled(event: PushEvent, name: &str, label: &str) -> Transition {
        Transition {
            profile_label: Some(label.into()),
            ..transition(event, name)
        }
    }

    fn snap_with(profiles: &[Option<&str>]) -> Snapshot {
        use crate::fleet::proto::{FleetSession, SessionInfo};
        Snapshot {
            machines: vec![],
            server_capabilities: vec![],
            sessions: profiles
                .iter()
                .enumerate()
                .map(|(i, p)| FleetSession {
                    machine: "mini-1".into(),
                    info: SessionInfo {
                        session_id: format!("s{i}"),
                        profile: p.map(str::to_owned),
                        ..SessionInfo::default()
                    },
                })
                .collect(),
        }
    }

    #[test]
    fn single_profile_fleet_has_no_prefix() {
        let snap = snap_with(&[Some("claude-work"), Some("claude-work"), None]);
        assert_eq!(profile_count(&snap), 1);
        let t = labelled(PushEvent::NeedsInput, "fix-login", "Work");
        assert_eq!(
            Notice::of(&t, true, profile_count(&snap)).body,
            "fix-login needs your input"
        );
        assert_eq!(profile_count(&snap_with(&[None, None])), 0);
    }

    #[test]
    fn two_profiles_prefix_the_label() {
        let snap = snap_with(&[Some("claude-work"), Some("claude-personal"), None]);
        assert_eq!(profile_count(&snap), 2);
        let t = labelled(PushEvent::NeedsInput, "fix-login", "Work");
        assert_eq!(
            Notice::of(&t, true, 2).body,
            "Work · fix-login needs your input"
        );
        let t = labelled(PushEvent::Finished, "fix-login", "Personal");
        assert_eq!(
            Notice::of(&t, true, 2).body,
            "Personal · fix-login finished"
        );
        // A session from an old agent has no profile: no prefix.
        let t = transition(PushEvent::Finished, "fix-login");
        assert_eq!(Notice::of(&t, true, 2).body, "fix-login finished");
    }

    #[test]
    fn generic_text_never_names_the_profile() {
        let t = labelled(PushEvent::NeedsInput, "fix-login", "Work");
        assert_eq!(Notice::of(&t, false, 2).body, "A session needs your input");
        let t = labelled(PushEvent::Finished, "fix-login", "Work");
        assert_eq!(Notice::of(&t, false, 3).body, "A session finished");
    }

    #[test]
    fn the_message_matches_the_contract() {
        let n = Notice::of(&transition(PushEvent::NeedsInput, "fix-login"), false, 1);
        let id = "a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c";
        assert_eq!(
            n.message("dev-token", true),
            json!({
                "token": "dev-token",
                "notification": {"title": "pooltime", "body": "A session needs your input"},
                "data": {"event": "needs_input", "session": id, "url": format!("pooltime://session/{id}")},
                "android": {"priority": "high", "collapse_key": id,
                            "notification": {"channel_id": "waiting", "tag": id}},
                "apns": {"headers": {"apns-collapse-id": id},
                         "payload": {"aps": {"sound": "default", "thread-id": id}}},
            })
        );
        let t = Notice::test().message("x", true);
        assert_eq!(t["data"], json!({"event": "test"}));
        assert_eq!(t["notification"]["body"], "pooltime test notification");
        assert!(t["android"].get("collapse_key").is_none());
    }

    const ID: &str = "a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c";

    #[test]
    fn each_category_maps_channel_priority_and_apns() {
        let cases = [
            (
                Category::NeedsInput,
                "needs_input",
                "waiting",
                "high",
                "active",
            ),
            (
                Category::Reminder,
                "reminder",
                "reminders",
                "high",
                "active",
            ),
            (
                Category::Finished,
                "finished",
                "finished",
                "normal",
                "passive",
            ),
            (Category::System, "system", "system", "normal", "active"),
        ];
        for (c, key, channel, prio, level) in cases {
            assert_eq!(
                (c.key(), c.channel(), c.android_priority(), c.apns_level()),
                (key, channel, prio, level)
            );
            let n = Notice {
                category: c,
                ..Notice::of(&transition(PushEvent::NeedsInput, "x"), false, 1)
            };
            let m = n.message("dev-token", false);
            assert_eq!(m["android"]["notification"]["channel_id"], channel);
            assert_eq!(m["android"]["priority"], prio);
            assert_eq!(m["data"]["group"], key, "the app groups by it");
            assert_eq!(m["apns"]["payload"]["aps"]["thread-id"], key);
            assert_eq!(m["apns"]["payload"]["aps"]["interruption-level"], level);
        }
        assert_eq!(Category::of(PushEvent::NeedsInput), Category::NeedsInput);
        assert_eq!(Category::of(PushEvent::Reminder), Category::Reminder);
        assert_eq!(Category::of(PushEvent::Finished), Category::Finished);
        assert_eq!(Notice::test().category, Category::System);
        let r = Notice::of(&transition(PushEvent::Reminder, "fix-login"), true, 1);
        assert_eq!(
            (r.category, r.event.as_str(), r.body.as_str()),
            (
                Category::Reminder,
                "reminder",
                "fix-login still needs your input"
            )
        );
        let r = Notice::of(&transition(PushEvent::Reminder, "fix-login"), false, 1);
        assert_eq!(r.body, "A session still needs your input");
    }

    #[test]
    fn finished_is_low_and_passive() {
        let n = Notice::of(&transition(PushEvent::Finished, "fix-login"), false, 1);
        let m = n.message("dev-token", false);
        assert_eq!(m["android"]["priority"], "normal");
        assert_eq!(m["android"]["notification"]["channel_id"], "finished");
        let aps = &m["apns"]["payload"]["aps"];
        assert_eq!(aps["interruption-level"], "passive");
        assert!(aps.get("sound").is_none(), "silent: {aps}");
        // The others keep their sound.
        let m = Notice::of(&transition(PushEvent::NeedsInput, "x"), false, 1).message("t", false);
        assert_eq!(m["apns"]["payload"]["aps"]["sound"], "default");
    }

    #[test]
    fn legacy_device_keeps_the_waiting_channel() {
        // A device that registered without prefs (an app from before categories) gets today's
        // message whatever the category: one `waiting` channel, high priority, its old thread.
        for e in [PushEvent::NeedsInput, PushEvent::Finished] {
            let m = Notice::of(&transition(e, "x"), false, 1).message("t", true);
            assert_eq!(m["android"]["notification"]["channel_id"], "waiting");
            assert_eq!(m["android"]["priority"], "high");
            assert!(m["data"].get("group").is_none());
            let aps = &m["apns"]["payload"]["aps"];
            assert_eq!(aps["thread-id"], ID);
            assert!(aps.get("interruption-level").is_none());
            assert_eq!(aps["sound"], "default");
        }
        let t = Notice::test().message("t", true);
        assert_eq!(t["android"]["notification"]["channel_id"], "waiting");
    }

    #[test]
    fn session_still_collapses_by_id() {
        for legacy in [true, false] {
            for e in [
                PushEvent::NeedsInput,
                PushEvent::Reminder,
                PushEvent::Finished,
            ] {
                let m = Notice::of(&transition(e, "x"), false, 1).message("t", legacy);
                assert_eq!(m["android"]["collapse_key"], ID);
                assert_eq!(m["android"]["notification"]["tag"], ID);
                assert_eq!(m["apns"]["headers"]["apns-collapse-id"], ID);
                assert_eq!(m["data"]["session"], ID);
            }
        }
    }

    #[test]
    fn bodies_are_generic_unless_names_are_included() {
        let f = |e, name: &str, names| Notice::of(&transition(e, name), names, 1).body;
        assert_eq!(f(PushEvent::Finished, "x", false), "A session finished");
        assert_eq!(
            f(PushEvent::NeedsInput, "fix-login", true),
            "fix-login needs your input"
        );
        assert_eq!(
            f(PushEvent::Finished, "fix-login", true),
            "fix-login finished"
        );
        let long = "n".repeat(80);
        let body = f(PushEvent::Finished, &long, true);
        assert_eq!(body.chars().count(), NAME_MAX + " finished".len());
        assert!(body.contains('…'));
    }

    #[test]
    fn prefs_default_and_clamp_minutes() {
        let p: PushPrefs = serde_json::from_value(json!({})).unwrap();
        assert_eq!(
            p,
            PushPrefs {
                needs_input: true,
                finished: true,
                reminders: true,
                reminder_minutes: 15
            }
        );
        let m = |n: u32| {
            PushPrefs {
                reminder_minutes: n,
                ..PushPrefs::default()
            }
            .clamped()
            .reminder_minutes
        };
        assert_eq!(
            [0, 5, 7, 10, 15, 20, 30, 45, 60, 600].map(m),
            [5, 5, 10, 10, 15, 30, 30, 60, 60, 60]
        );
    }

    #[test]
    fn finished_off_skips_finished_pushes_for_that_device_only() {
        let device = |token: &str, prefs: Option<PushPrefs>| PushToken {
            token: token.into(),
            name: "phone".into(),
            platform: super::super::auth::Platform::Android,
            prefs,
        };
        let quiet = PushPrefs {
            finished: false,
            ..PushPrefs::default()
        };
        let no_reminders = PushPrefs {
            reminders: false,
            needs_input: false,
            ..PushPrefs::default()
        };
        let deaf = PushPrefs {
            needs_input: false,
            ..PushPrefs::default()
        };
        let devices = [
            device("loud", Some(PushPrefs::default())),
            device("quiet", Some(quiet)),
            device("legacy", None),
            device("calm", Some(no_reminders)),
            device("deaf", Some(deaf)),
        ];
        let to = |c: Category| -> Vec<&str> {
            devices
                .iter()
                .filter(|d| d.wants(c))
                .map(|d| d.token.as_str())
                .collect()
        };
        assert_eq!(to(Category::Finished), ["loud", "legacy", "calm", "deaf"]);
        assert_eq!(to(Category::NeedsInput), ["loud", "quiet", "legacy"]);
        assert_eq!(
            to(Category::Reminder),
            ["loud", "quiet"],
            "an old app gets no reminders, nor one with Needs you off"
        );
        assert_eq!(
            to(Category::System),
            ["loud", "quiet", "legacy", "calm", "deaf"]
        );
    }

    #[test]
    fn tally_reads_as_a_sentence() {
        let t = Tally {
            sent: 2,
            dropped: 1,
            ..Tally::default()
        };
        assert_eq!(t.to_string(), "sent 2, dropped 1 unregistered token");
        assert_eq!(Tally::default().to_string(), "sent 0");
    }

    #[test]
    fn a_disabled_or_unconfigured_push_says_why() {
        let e = load(&PushCfg::default()).err().unwrap().to_string();
        assert!(e.contains("disabled"), "{e}");
        let e = load(&PushCfg {
            enabled: true,
            ..PushCfg::default()
        })
        .err()
        .unwrap()
        .to_string();
        assert!(e.contains("service account"), "{e}");
        assert!(!Push::from_cfg(&PushCfg {
            enabled: true,
            ..PushCfg::default()
        })
        .active());
    }
}
