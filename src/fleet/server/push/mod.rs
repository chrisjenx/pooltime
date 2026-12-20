//! Remote push notifications (`[fleet.push]`): when a session starts needing input or finishes,
//! the fleet server sends a Firebase Cloud Messaging push to every device views registered.
//! Each owner uses their own Firebase project (`docs/push.md`). Logs carry counts and outcomes
//! only: never device tokens, access tokens or the service account.

pub mod fcm;
pub mod gate;
pub mod presence;
pub mod remind;
pub mod watch;

#[cfg(test)]
pub(crate) mod fake;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::fcm::{Fcm, Outcome};
use self::gate::Held;
use self::remind::{Reminders, Wait};
use self::watch::{Detector, Limiter, Transition};
use super::assistant::claims::Fate;
use super::auth::FleetAuth;
pub use super::auth::PushToken;
use super::FleetState;
use crate::config::{AndroidPushCfg, PushCfg, PushEvent};
use crate::fleet::proto::Snapshot;
use crate::util::now_ms;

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
    /// The one sender, shared by the transition watcher ([`spawn`]) and [`held`], so the rate
    /// limits and backoff cover every push.
    sender: Option<tokio::sync::Mutex<Sender>>,
}

/// The rate limiter and dispatcher all pushes go through, and the pushes held while the owner
/// is at a view.
struct Sender {
    limiter: Limiter,
    dispatcher: Dispatcher,
    held: Held,
}

impl Push {
    /// Off when `cfg` says so; with one clear warning (and off) when the service account is
    /// missing or broken, so the fleet server runs on without pushes.
    pub fn from_cfg(cfg: &PushCfg) -> Push {
        let sender = if cfg.enabled {
            match load(cfg) {
                Ok(f) => {
                    tracing::info!(events = cfg.events.len(), "fleet push notifications on");
                    Some(tokio::sync::Mutex::new(Sender {
                        limiter: Limiter::new(cfg.min_interval),
                        dispatcher: Dispatcher::new(Arc::new(f)),
                        held: Held::default(),
                    }))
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
            sender,
        }
    }

    pub fn active(&self) -> bool {
        self.sender.is_some()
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
            // A held item is the assistant's "needs you" for a stall: the same kind of notice,
            // so a device with Needs you off gets neither.
            PushEvent::NeedsInput | PushEvent::Held => Category::NeedsInput,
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
    /// `data.event`: `needs_input`, `reminder`, `finished`, `held` or `test`.
    pub event: String,
    pub category: Category,
    pub session: Option<String>,
    /// No sound: a later push of one catch-up batch (only the first of it sounds).
    pub silent: bool,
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
    /// The notice for `t`: generic wording unless `include_names`, never transcript text (the
    /// session's name is the only text of a session it carries). With
    /// names, and when the fleet's sessions span `profiles` ≥ 2 profiles, the body starts with
    /// the session's profile label ("Work · …").
    pub fn of(t: &Transition, include_names: bool, profiles: usize) -> Notice {
        let body = match (include_names, t.event) {
            (false, PushEvent::NeedsInput) => "A session needs your input".to_string(),
            (false, PushEvent::Finished) => "A session finished".to_string(),
            (false, PushEvent::Held) => "A session needs you".to_string(),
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
                    PushEvent::Held => format!("{name} needs you"),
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
            silent: false,
        }
    }

    pub fn test() -> Notice {
        Notice {
            title: "pooltime".into(),
            body: "pooltime test notification".into(),
            event: "test".into(),
            category: Category::System,
            session: None,
            silent: false,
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
        if (legacy || c.sound()) && !self.silent {
            aps["sound"] = json!("default");
        }
        if !legacy {
            data["group"] = json!(c.key());
            aps["thread-id"] = json!(c.key());
            let level = if self.silent {
                "passive"
            } else {
                c.apns_level()
            };
            aps["interruption-level"] = json!(level);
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

/// `transitions` less the generic "needs input" ones of sessions the assistant claims
/// (`defers`): it may answer those itself, and a held item is their "needs you" push. A test
/// wrapper around [`held_back`], which the push task uses (it needs what was taken out too).
#[cfg(test)]
pub fn deferred(transitions: Vec<Transition>, defers: impl Fn(&str) -> bool) -> Vec<Transition> {
    held_back(transitions, defers).0
}

/// What goes now, and what the assistant claims (the generic needs-input pushes of sessions it
/// may answer), in order.
pub fn held_back(
    transitions: Vec<Transition>,
    defers: impl Fn(&str) -> bool,
) -> (Vec<Transition>, Vec<Transition>) {
    transitions
        .into_iter()
        .partition(|t| !(t.event == PushEvent::NeedsInput && defers(&t.session_id)))
}

/// Generic pushes the assistant held back, by session, until its claim ends. At most this many
/// are kept; one that does not fit is sent at once instead.
const STASH_MAX: usize = 256;

struct Stashed {
    transition: Transition,
    /// Unix ms it was held back: a claim that ended after this owns it.
    taken_ms: u64,
    /// Unix ms the push path last saw the session not waiting, stamped after that read: a claim
    /// begun by a pass that read the fleet later owns it too, whenever it ended.
    clear_ms: u64,
    /// When its wait for a claim to settle began: when it was taken, or when its session came
    /// back after being gone.
    settle_from: Instant,
    /// Since when its session has been missing from the snapshots (its machine went offline,
    /// say): the entry is forgotten [`watch::FORGET_AFTER`] after that, as the detector forgets
    /// the session.
    absent_since: Option<Instant>,
}

/// Hold `t` back, or give it back when the stash is full (it is then sent at once).
fn stash_put(
    stash: &mut HashMap<String, Stashed>,
    t: Transition,
    (taken_ms, clear_ms): (u64, u64),
    now: Instant,
) -> Option<Transition> {
    if stash.len() >= STASH_MAX && !stash.contains_key(&t.session_id) {
        return Some(t);
    }
    stash.insert(
        t.session_id.clone(),
        Stashed {
            transition: t,
            taken_ms,
            clear_ms,
            settle_from: now,
            absent_since: None,
        },
    );
    None
}

/// This tick's transitions, as far as `events` says they go at all: what goes now, and the
/// sessions whose generic push goes now because the stash had no room (the assistant is told,
/// so a held item for them does not push again). A generic needs-input push the assistant
/// claims is stashed; one `events` leaves out is neither stashed nor sent, so a held item is
/// still the push for it. `stamps` are when it is taken and when the push path last saw the
/// sessions not waiting (its previous read), in Unix ms.
fn intake(
    all: Vec<Transition>,
    events: &[PushEvent],
    defers: impl Fn(&str) -> bool,
    stash: &mut HashMap<String, Stashed>,
    stamps: (u64, u64),
    now: Instant,
) -> (Vec<Transition>, Vec<String>) {
    let wanted = all
        .into_iter()
        .filter(|t| events.contains(&t.event))
        .collect();
    let (mut go, claimed) = held_back(wanted, defers);
    let mut crowded = Vec::new();
    for t in claimed {
        if let Some(t) = stash_put(stash, t, stamps, now) {
            crowded.push(t.session_id.clone());
            go.push(t);
        }
    }
    (go, crowded)
}

/// Settle the stash against what the assistant says now: the pushes due now, late because the
/// assistant let go while the session still needs input. A session missing from the snapshot
/// keeps its entry (its machine may come back) for [`watch::FORGET_AFTER`] from when it went
/// missing, and is settled afresh when it returns; one that no longer needs input loses it.
fn release_stash(
    stash: &mut HashMap<String, Stashed>,
    snap: &Snapshot,
    now: Instant,
    fate: impl Fn(&str, &Stashed, Duration) -> Fate,
) -> Vec<Transition> {
    let mut due = Vec::new();
    stash.retain(|id, s| {
        let Some(session) = snap.sessions.iter().find(|x| x.info.session_id == *id) else {
            let since = *s.absent_since.get_or_insert(now);
            return now.saturating_duration_since(since) < watch::FORGET_AFTER;
        };
        if !watch::needs_input(session) {
            return false;
        }
        if s.absent_since.take().is_some() {
            s.settle_from = now;
        }
        match fate(id, s, now.saturating_duration_since(s.settle_from)) {
            Fate::Wait => true,
            Fate::Drop => false,
            Fate::Deliver => {
                due.push(s.transition.clone());
                false
            }
        }
    });
    due
}

/// The assistant (when on) is answering this session itself, so a generic push would be early.
/// `clear_ms`: for a wait the push path just saw begin, when it last saw the session not waiting
/// ([`super::assistant::Assistant::defers_push`]).
fn claims(state: &FleetState, session_id: &str, clear_ms: Option<u64>) -> bool {
    state
        .assistant
        .as_ref()
        .is_some_and(|a| a.defers_push(session_id, clear_ms))
}

/// A wait the assistant claimed: the wait's start, and the last tick it was still claimed.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Claimed {
    since: Instant,
    until: Instant,
}

/// The waits that may get reminders. None for a session the assistant is handling (`claimed`:
/// its claim is live, or its generic push is still stashed): its owner has not been told yet,
/// so there is nothing to remind of. Once the claim ends (the held or late generic push is what
/// tells the owner), its reminders count from then, not from when the wait began, so the first
/// one never lands right after that push. `memo` keeps, per session, the wait it last saw
/// claimed; it is cleared when that wait ends.
fn unclaimed_waits(
    waits: &[(Wait, Transition)],
    claimed: impl Fn(&str) -> bool,
    memo: &mut HashMap<String, Claimed>,
    now: Instant,
) -> Vec<(Wait, Transition)> {
    let mut out = Vec::new();
    for (w, t) in waits {
        if claimed(&w.session_id) {
            memo.insert(
                w.session_id.clone(),
                Claimed {
                    since: w.since,
                    until: now,
                },
            );
            continue;
        }
        let mut w = w.clone();
        if let Some(c) = memo.get(&w.session_id).filter(|c| c.since == w.since) {
            w.since = c.until;
        }
        out.push((w, t.clone()));
    }
    memo.retain(|id, c| {
        waits
            .iter()
            .any(|(w, _)| w.session_id == *id && w.since == c.since)
    });
    out
}

/// Watch `state`'s sessions and push their transitions, while `state` lives. Nothing when pushes
/// are off.
pub fn spawn(state: &Arc<FleetState>) {
    if !state.push.active() {
        return;
    }
    let weak: Weak<FleetState> = Arc::downgrade(state);
    let mut changed = state.changed.subscribe();
    let cfg = state.push.cfg.clone();
    tokio::spawn(async move {
        let mut detector = Detector::default();
        let mut stash: HashMap<String, Stashed> = HashMap::new();
        let mut reminders = Reminders::default();
        let mut claimed_until: HashMap<String, Claimed> = HashMap::new();
        // Unix ms just after the previous read: a session the detector sees start waiting now
        // was not waiting (or not listed) then. The assistant may find that same wait, and even
        // answer it, before this loop looks again, so its claim is matched to the wait by when
        // each side read the fleet.
        let mut last_read_ms = 0;
        loop {
            {
                let Some(state) = weak.upgrade() else { return };
                let Some(sender) = state.push.sender.as_ref() else {
                    return;
                };
                let snap = state.snapshot();
                let read_ms = now_ms();
                let clear_ms = std::mem::replace(&mut last_read_ms, read_ms);
                let now = Instant::now();
                let (mut transitions, crowded) = intake(
                    detector.next(&snap, now),
                    &cfg.events,
                    |id| claims(&state, id, Some(clear_ms)),
                    &mut stash,
                    (read_ms, clear_ms),
                    now,
                );
                if let Some(a) = state.assistant.as_ref() {
                    for id in &crowded {
                        a.note_pushed(id);
                    }
                }
                // What the assistant let go of while the session still needs input goes now,
                // late; what it held or replied to, never.
                match state.assistant.as_ref() {
                    Some(a) => {
                        transitions.extend(release_stash(&mut stash, &snap, now, |id, s, age| {
                            a.stash_fate(id, s.taken_ms, s.clear_ms, age)
                        }))
                    }
                    None => stash.clear(),
                }
                // The presence gate: while the owner is at a view nothing goes, and what still
                // matters goes once they have been away `idle_after`.
                let active = state.presence.active(now, cfg.idle_after);
                {
                    let mut sender = sender.lock().await;
                    let Sender {
                        limiter,
                        dispatcher,
                        held,
                    } = &mut *sender;
                    if active {
                        transitions.retain(|t| {
                            held.hold(t.clone(), now).is_some() // full: it goes now
                        });
                    }
                    if !transitions.is_empty() {
                        let tally = deliver(
                            &state.auth,
                            &cfg,
                            &transitions,
                            profile_count(&snap),
                            limiter,
                            dispatcher,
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
                    if !active && !held.is_empty() {
                        let waiting: HashSet<&str> = detector
                            .waits()
                            .iter()
                            .map(|(w, _)| w.session_id.as_str())
                            .collect();
                        let seen = |at| state.presence.input_after(at);
                        let due = held.release(
                            |id| waiting.contains(id),
                            |id| finished_now(&snap, id),
                            seen,
                        );
                        let moves = held.release_moves(seen);
                        let mut tally = catch_up(
                            &state.auth,
                            &cfg,
                            &due,
                            CatchUp {
                                held,
                                reminders: &mut reminders,
                                limiter,
                                dispatcher,
                            },
                            profile_count(&snap),
                            now,
                        )
                        .await;
                        for n in &moves {
                            let t = send_move(&state.auth, n, limiter, dispatcher).await;
                            tally.sent += t.sent;
                            tally.dropped += t.dropped;
                            tally.failed += t.failed;
                            tally.skipped += t.skipped;
                        }
                        if !due.is_empty() || !moves.is_empty() {
                            tracing::info!(
                                held = due.len() + moves.len(),
                                sent = tally.sent,
                                dropped = tally.dropped,
                                failed = tally.failed,
                                skipped = tally.skipped,
                                "fleet push: caught up after the owner left"
                            );
                        }
                    }
                }
                // Reminders follow `needs_input`: without it there is nothing to remind of.
                // None for a session the assistant is handling (its owner was not told yet),
                // nor while the owner is at a view.
                let waits = quiet_reminders(
                    active,
                    unclaimed_waits(
                        detector.waits(),
                        |id| claims(&state, id, None) || stash.contains_key(id),
                        &mut claimed_until,
                        now,
                    ),
                    &mut reminders,
                    now,
                );
                if cfg.events.contains(&PushEvent::NeedsInput) && !waits.is_empty() {
                    let mut sender = sender.lock().await;
                    let Sender {
                        limiter,
                        dispatcher,
                        ..
                    } = &mut *sender;
                    let tally = remind(
                        &state.auth,
                        &cfg,
                        &waits,
                        &mut reminders,
                        profile_count(&snap),
                        limiter,
                        dispatcher,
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

/// The assistant holds an item for the owner: one "needs you" push for session `session_id`,
/// called `name`. The caller sends it once per new item, for sessions at `safe` or above only.
/// It goes out when `events` has `needs_input` (the generic push the assistant took over) or
/// `held`; through the same limiter and sender as every push. Carries the session's name and
/// profile label (as [`Notice::of`] says) and nothing the session said.
pub async fn held(state: &FleetState, session_id: &str, name: &str) {
    let cfg = &state.push.cfg;
    let Some(sender) = state.push.sender.as_ref() else {
        return;
    };
    if !cfg
        .events
        .iter()
        .any(|e| matches!(e, PushEvent::NeedsInput | PushEvent::Held))
    {
        return;
    }
    let snap = state.snapshot();
    let profile_label = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == session_id)
        .and_then(watch::profile_label_of);
    let transition = Transition {
        session_id: session_id.to_string(),
        name: name.to_string(),
        event: PushEvent::Held,
        profile_label,
    };
    let mut sender = sender.lock().await;
    let Sender {
        limiter,
        dispatcher,
        held,
    } = &mut *sender;
    // The owner is at a view: it goes once they have left, if the session still waits.
    let Some(transition) = (match state.owner_active() {
        true => held.hold(transition, Instant::now()),
        false => Some(transition),
    }) else {
        return;
    };
    let tally = deliver(
        &state.auth,
        cfg,
        &[transition],
        profile_count(&snap),
        limiter,
        dispatcher,
    )
    .await;
    tracing::info!(
        sent = tally.sent,
        dropped = tally.dropped,
        failed = tally.failed,
        skipped = tally.skipped,
        "fleet push: held item"
    );
}

/// The longest error a "Move stuck" push carries, in characters.
const STUCK_ERROR_MAX: usize = 160;

/// The push for move `rec` as its record stands ([`moved`]).
pub fn move_notice(rec: &super::moves::MoveRecord, include_names: bool) -> Notice {
    use crate::fleet::proto::MoveStep;
    let ok = matches!(
        rec.state,
        MoveStep::Running | MoveStep::CleaningUp | MoveStep::Done
    );
    let name = if include_names && !rec.name.trim().is_empty() {
        let mut n: String = rec.name.chars().take(NAME_MAX).collect();
        if rec.name.chars().count() > NAME_MAX {
            n.pop();
            n.push('…');
        }
        n
    } else {
        "A session".to_owned()
    };
    if ok {
        return Notice {
            title: format!("Moved to {}", rec.to),
            body: name,
            event: "moved".into(),
            category: Category::Finished,
            session: Some(rec.session_id.clone()),
            silent: false,
        };
    }
    if let (true, false, Some(e)) = (rec.committed(), rec.target_done, rec.error.as_deref()) {
        // The error may name folders and branches: only with names on.
        let body = if include_names {
            let mut short: String = e.chars().take(STUCK_ERROR_MAX).collect();
            if e.chars().count() > STUCK_ERROR_MAX {
                short.pop();
                short.push('…');
            }
            format!("could not start on {}: {short}", rec.to)
        } else {
            format!("could not start on {}", rec.to)
        };
        return Notice {
            title: "Move stuck".into(),
            body,
            event: "move_stuck".into(),
            category: Category::System,
            session: Some(rec.session_id.clone()),
            silent: false,
        };
    }
    Notice {
        title: "Move failed".into(),
        body: format!("{name} stays on {}", rec.from),
        event: "move_failed".into(),
        category: Category::System,
        session: Some(rec.session_id.clone()),
        silent: false,
    }
}

/// A move ended: "Moved to <machine>" once the target runs the session, "Move stuck" while its
/// start on the target keeps failing after the commit, else "Move failed".
/// Through the same sender as every push (its backoff, not its per-event limits: moves are
/// rare and asked for). The body is the session's name (when `include_names`), never its text.
pub async fn moved(state: &FleetState, rec: &super::moves::MoveRecord) {
    let Some(sender) = state.push.sender.as_ref() else {
        return;
    };
    let notice = move_notice(rec, state.push.cfg.include_names);
    let mut sender = sender.lock().await;
    let Sender {
        limiter,
        dispatcher,
        held,
    } = &mut *sender;
    // The owner is at a view: it goes once they have left ("Moved to" only if not seen there).
    let Some(notice) = (match state.owner_active() {
        true => held.hold_move(notice, Instant::now()),
        false => Some(notice),
    }) else {
        return;
    };
    let tally = send_move(&state.auth, &notice, limiter, dispatcher).await;
    tracing::info!(
        sent = tally.sent,
        dropped = tally.dropped,
        failed = tally.failed,
        skipped = tally.skipped,
        "fleet push: move"
    );
}

/// A move push to every device that wants it: through the sender's backoff, not its limits.
async fn send_move(
    auth: &FleetAuth,
    notice: &Notice,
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
    for device in devices.iter().filter(|d| d.wants(notice.category)) {
        if dispatcher.backing_off() {
            tally.skipped += 1;
            continue;
        }
        let o = dispatcher.send(auth, notice, device).await;
        if o == Outcome::Unregistered {
            limiter.forget(&device.token);
        }
        count(&mut tally, &o);
    }
    tally
}

/// Whether session `id` is finished now (done or failed, nothing it started still running):
/// a held "finished" of a session that started a new turn is old news.
fn finished_now(snap: &Snapshot, id: &str) -> bool {
    use crate::fleet::proto::SessionState;
    snap.sessions
        .iter()
        .find(|s| s.info.session_id == id)
        .is_some_and(|s| {
            matches!(s.info.state, SessionState::Done | SessionState::Failed) && !watch::busy(s)
        })
}

/// While the owner is at a view: no reminders, and each wait's reminder clock starts over, so
/// the next one is an interval after they left.
fn quiet_reminders(
    active: bool,
    waits: Vec<(Wait, Transition)>,
    reminders: &mut Reminders,
    now: Instant,
) -> Vec<(Wait, Transition)> {
    if !active {
        return waits;
    }
    for (w, _) in &waits {
        reminders.restart(&w.session_id, now);
    }
    Vec::new()
}

/// What a catch-up works with.
struct CatchUp<'a> {
    held: &'a mut Held,
    reminders: &'a mut Reminders,
    limiter: &'a mut Limiter,
    dispatcher: &'a mut Dispatcher,
}

/// Send the held pushes `due` now that the owner left: one per session and device, past the
/// per-session interval but within each device's cap. One the cap (or a backoff) holds back
/// for a device stays held and is retried on the next tick; the rest is done with, and the
/// reminders of its wait count from now. Only the first push to a device in one batch sounds.
async fn catch_up(
    auth: &FleetAuth,
    cfg: &PushCfg,
    due: &[Transition],
    c: CatchUp<'_>,
    profiles: usize,
    now: Instant,
) -> Tally {
    let CatchUp {
        held,
        reminders,
        limiter,
        dispatcher,
    } = c;
    let mut tally = Tally::default();
    if due.is_empty() {
        return tally;
    }
    let devices = match auth.push_tokens(None) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            return tally;
        }
    };
    let mut sounded: HashSet<String> = HashSet::new();
    for t in due {
        let notice = Notice::of(t, cfg.include_names, profiles);
        let mut short = false;
        for device in devices.iter().filter(|d| d.wants(notice.category)) {
            if held.reached(&t.session_id, &device.token) {
                continue;
            }
            if dispatcher.backing_off() || !limiter.allow_catch_up(&device.token, now) {
                tally.skipped += 1;
                short = true;
                continue;
            }
            let silent = notice.category.sound() && !sounded.insert(device.token.clone());
            let n = Notice {
                silent,
                ..notice.clone()
            };
            let o = dispatcher.send(auth, &n, device).await;
            match o {
                Outcome::RetryLater(_) => short = true,
                Outcome::Unregistered => limiter.forget(&device.token),
                _ => held.mark_reached(&t.session_id, &device.token),
            }
            count(&mut tally, &o);
        }
        if !short {
            held.sent(&t.session_id, t.event);
            reminders.restart(&t.session_id, now);
        }
    }
    tally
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
    use crate::fleet::server::auth::FleetAuth;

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
            offline_sessions: Vec::new(),
            owner_active: false,
            machines: vec![],
            server_capabilities: vec![],
            assistant: None,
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
                    offline_since: None,
                    placement: None,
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

    #[test]
    fn held_notice_wording() {
        let f = |names| Notice::of(&transition(PushEvent::Held, "fix-login"), names, 1);
        assert_eq!(f(false).body, "A session needs you");
        assert_eq!(f(true).body, "fix-login needs you");
        assert_eq!(f(true).event, "held");
        assert_eq!(f(false).title, "pooltime");
        // The name is cut like the generic ones.
        let long = "n".repeat(80);
        let body = Notice::of(&transition(PushEvent::Held, &long), true, 1).body;
        assert_eq!(body.chars().count(), NAME_MAX + " needs you".len());
        assert!(body.contains('…'));
    }

    #[test]
    fn held_notice_follows_the_profile_label_rule() {
        let t = labelled(PushEvent::Held, "fix-login", "Work");
        assert_eq!(Notice::of(&t, true, 2).body, "Work · fix-login needs you");
        assert_eq!(Notice::of(&t, true, 1).body, "fix-login needs you");
        assert_eq!(Notice::of(&t, true, 0).body, "fix-login needs you");
        // The generic text never names the profile.
        assert_eq!(Notice::of(&t, false, 2).body, "A session needs you");
        // No label (an old agent): no prefix.
        let t = transition(PushEvent::Held, "fix-login");
        assert_eq!(Notice::of(&t, true, 2).body, "fix-login needs you");
    }

    #[test]
    fn generic_needs_input_is_deferred_only_for_claimed_sessions() {
        let t = |id: &str, event| Transition {
            session_id: id.into(),
            ..transition(event, "fix-login")
        };
        let all = vec![
            t("s1", PushEvent::NeedsInput),
            t("s2", PushEvent::NeedsInput),
            t("s1", PushEvent::Finished),
        ];
        assert_eq!(
            deferred(all.clone(), |id| id == "s1"),
            [t("s2", PushEvent::NeedsInput), t("s1", PushEvent::Finished)]
        );
        assert_eq!(deferred(all.clone(), |_| false), all);
        assert!(deferred(vec![t("s1", PushEvent::NeedsInput)], |_| true).is_empty());
    }

    #[test]
    fn held_is_an_event_of_its_own() {
        assert_eq!(PushEvent::Held.as_str(), "held");
        assert!(!PushCfg::default().events.contains(&PushEvent::Held));
    }

    use crate::config::AssistantCfg;
    use crate::fleet::proto::{MachineReport, SessionInfo, SessionState};
    use crate::fleet::server::Settings;

    fn report(state: &FleetState, sessions: Vec<SessionInfo>) {
        state.registry().report(
            "mini-1",
            MachineReport {
                machine: "mini-1".into(),
                sessions,
                ..MachineReport::default()
            },
            Instant::now(),
        );
        state.bump();
    }

    fn snap_of(infos: Vec<SessionInfo>) -> Snapshot {
        use crate::fleet::proto::FleetSession;
        Snapshot {
            offline_sessions: Vec::new(),
            owner_active: false,
            machines: vec![],
            server_capabilities: vec![],
            assistant: None,
            sessions: infos
                .into_iter()
                .map(|info| FleetSession {
                    machine: "mini-1".into(),
                    info,
                    offline_since: None,
                    placement: None,
                })
                .collect(),
        }
    }

    fn info(id: &str, state: SessionState, profile: &str, label: &str) -> SessionInfo {
        SessionInfo {
            session_id: id.into(),
            name: "fix-login".into(),
            state,
            profile: Some(profile.into()),
            profile_label: Some(label.into()),
            ..SessionInfo::default()
        }
    }

    /// A fleet whose push goes to `fake`, one phone registered, assistant as `assistant`.
    fn fleet(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        assistant: bool,
        change: impl FnOnce(&mut PushCfg),
    ) -> Arc<FleetState> {
        fleet_with(dir, fake, assistant, None, change)
    }

    /// [`fleet`] with a phone whose app sent notification settings `prefs`.
    fn fleet_with(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        assistant: bool,
        prefs: Option<PushPrefs>,
        change: impl FnOnce(&mut PushCfg),
    ) -> Arc<FleetState> {
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        fake::register_phone_with(&auth, prefs.as_ref());
        let mut push = fake.cfg(dir);
        change(&mut push);
        let settings = Settings {
            push,
            assistant: AssistantCfg {
                enabled: assistant,
                ..AssistantCfg::default()
            },
            assistant_dir: assistant.then(|| dir.join("assistant")),
            ..Settings::default()
        };
        FleetState::new(auth, settings)
    }

    #[tokio::test]
    async fn held_pushes_with_the_session_name_and_profile_label() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |p| p.include_names = true);
        report(
            &state,
            vec![
                info("s1", SessionState::Blocked, "claude-work", "Work"),
                info("s2", SessionState::Working, "claude-personal", "Personal"),
            ],
        );
        held(&state, "s1", "fix-login").await;
        fake.wait_for(1).await;
        let m = &fake.messages()[0];
        assert_eq!(m["token"], "live-token");
        assert_eq!(m["notification"]["title"], "pooltime");
        assert_eq!(m["notification"]["body"], "Work · fix-login needs you");
        assert_eq!(m["data"]["event"], "held");
        assert_eq!(m["data"]["session"], "s1");
        assert_eq!(m["data"]["url"], "pooltime://session/s1");

        // One profile: no prefix. Names off: generic text.
        let d2 = tempfile::tempdir().unwrap();
        let fake2 = fake::fake_fcm().await;
        let state = fleet(d2.path(), &fake2, true, |_| {});
        report(
            &state,
            vec![info("s1", SessionState::Blocked, "claude-work", "Work")],
        );
        held(&state, "s1", "fix-login").await;
        fake2.wait_for(1).await;
        assert_eq!(
            fake2.messages()[0]["notification"]["body"],
            "A session needs you"
        );
    }

    #[tokio::test]
    async fn held_pushes_when_needs_input_or_held_is_on() {
        use PushEvent::{Finished, Held, NeedsInput};
        for (events, expect) in [
            (vec![NeedsInput, Finished], 1),
            (vec![Held], 1),
            (vec![NeedsInput, Held], 1),
            (vec![Finished], 0),
            (vec![], 0),
        ] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = fleet(d.path(), &fake, true, |p| p.events = events.clone());
            report(
                &state,
                vec![info("s1", SessionState::Blocked, "claude-work", "Work")],
            );
            held(&state, "s1", "fix-login").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(fake.messages().len(), expect, "{events:?}");
        }
    }

    #[tokio::test]
    async fn held_is_silent_with_push_off() {
        let d = tempfile::tempdir().unwrap();
        let auth = FleetAuth::open(&d.path().join("fleet.db")).unwrap();
        let state = FleetState::new(auth, Settings::default());
        assert!(!state.push.active());
        held(&state, "s1", "fix-login").await; // returns, sends nothing, does not panic
    }

    #[tokio::test]
    async fn assistant_off_pushes_exactly_as_before() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, false, |_| {});
        assert!(state.assistant.is_none());
        assert!(
            !claims(&state, "s0", None),
            "nothing is claimed with the assistant off"
        );
        report(
            &state,
            vec![
                info("s0", SessionState::Working, "claude-work", "Work"),
                info("s1", SessionState::Working, "claude-work", "Work"),
            ],
        );
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await; // the baseline
        report(
            &state,
            vec![
                info("s0", SessionState::Blocked, "claude-work", "Work"),
                info("s1", SessionState::Done, "claude-work", "Work"),
            ],
        );
        fake.wait_for(2).await;
        tokio::time::sleep(Duration::from_millis(600)).await;
        let mut sent = fake.messages();
        sent.sort_by_key(|m| m["data"]["session"].as_str().unwrap().to_string());
        assert_eq!(sent.len(), 2, "{:?}", fake.events());
        assert_eq!(
            sent[0],
            json!({
                "token": "live-token",
                "notification": {"title": "pooltime", "body": "A session needs your input"},
                "data": {"event": "needs_input", "session": "s0", "url": "pooltime://session/s0"},
                "android": {"priority": "high", "collapse_key": "s0",
                            "notification": {"channel_id": "waiting", "tag": "s0"}},
                "apns": {"headers": {"apns-collapse-id": "s0"},
                         "payload": {"aps": {"sound": "default", "thread-id": "s0"}}},
            })
        );
        assert_eq!(sent[1]["data"]["event"], "finished");
        assert_eq!(sent[1]["notification"]["body"], "A session finished");
    }

    #[test]
    fn held_back_splits_what_deferred_drops() {
        let t = |id: &str, event| Transition {
            session_id: id.into(),
            ..transition(event, "fix-login")
        };
        let all = vec![
            t("s1", PushEvent::NeedsInput),
            t("s2", PushEvent::NeedsInput),
            t("s1", PushEvent::Finished),
        ];
        let (go, held) = held_back(all, |id| id == "s1");
        assert_eq!(
            go,
            [t("s2", PushEvent::NeedsInput), t("s1", PushEvent::Finished)]
        );
        assert_eq!(held, [t("s1", PushEvent::NeedsInput)]);
    }

    fn stashed(ids: &[&str], now: Instant) -> HashMap<String, Stashed> {
        let mut stash = HashMap::new();
        for id in ids {
            let transition = Transition {
                session_id: id.to_string(),
                ..transition(PushEvent::NeedsInput, "fix-login")
            };
            assert!(stash_put(&mut stash, transition, (1000, 900), now).is_none());
        }
        stash
    }

    #[test]
    fn the_stash_is_settled_by_what_the_assistant_says() {
        let waiting = |id: &str| info(id, SessionState::Blocked, "claude-work", "Work");
        let working = |id: &str| info(id, SessionState::Working, "claude-work", "Work");
        let snap = snap_of(vec![
            waiting("wait"),
            waiting("drop"),
            waiting("late"),
            working("moved-on"),
        ]);
        let now = Instant::now();
        let mut stash = stashed(&["wait", "drop", "late", "moved-on"], now);
        let due = release_stash(&mut stash, &snap, now, |id, s, _| {
            assert_eq!(
                (s.taken_ms, s.clear_ms),
                (1000, 900),
                "the claim is asked when the stash was taken and the session last seen clear"
            );
            match id {
                "wait" => Fate::Wait,
                "drop" => Fate::Drop,
                _ => Fate::Deliver,
            }
        });
        // Delivered late: only the session that still needs input and the assistant let go of.
        assert_eq!(
            due.iter()
                .map(|t| t.session_id.as_str())
                .collect::<Vec<_>>(),
            ["late"]
        );
        assert_eq!(due[0].event, PushEvent::NeedsInput);
        // Kept: only the one still waiting on the assistant. Moved-on is forgotten.
        assert_eq!(stash.keys().collect::<Vec<_>>(), ["wait"]);
        // The age the stash has waited is passed on.
        let mut stash = stashed(&["wait"], now);
        let later = now + Duration::from_secs(7);
        release_stash(&mut stash, &snap, later, |_, _, age| {
            assert_eq!(age, Duration::from_secs(7));
            Fate::Wait
        });
    }

    #[test]
    fn a_vanished_session_keeps_its_stash_and_is_settled_afresh_when_it_returns() {
        let blocked = snap_of(vec![info(
            "s1",
            SessionState::Blocked,
            "claude-work",
            "Work",
        )]);
        let gone = snap_of(vec![]);
        let t0 = Instant::now();
        let mut stash = stashed(&["s1"], t0);
        let never = |_: &str, _: &Stashed, _: Duration| -> Fate {
            panic!("no one asked about a missing session")
        };
        // Gone for a while: kept, nothing asked, nothing sent.
        assert!(release_stash(&mut stash, &gone, t0 + Duration::from_secs(5), never).is_empty());
        assert!(release_stash(&mut stash, &gone, t0 + Duration::from_secs(600), never).is_empty());
        assert_eq!(stash.len(), 1);
        // Back, and needing input: its wait starts over from now (the assistant's claim is gone).
        let back = t0 + Duration::from_secs(601);
        let due = release_stash(&mut stash, &blocked, back, |_, s, age| {
            assert_eq!((s.taken_ms, age), (1000, Duration::ZERO));
            Fate::Wait
        });
        assert!(due.is_empty());
        let due = release_stash(
            &mut stash,
            &blocked,
            back + Duration::from_secs(11),
            |_, _, age| {
                assert_eq!(age, Duration::from_secs(11));
                Fate::Deliver
            },
        );
        assert_eq!(due.len(), 1);
        assert!(stash.is_empty());
        // Gone for as long as the fleet remembers a session (counted from when it went, not from
        // when the push was held back): forgotten.
        let mut stash = stashed(&["s1"], t0);
        release_stash(&mut stash, &gone, t0, never);
        let long = t0 + watch::FORGET_AFTER;
        assert!(release_stash(&mut stash, &gone, long - Duration::from_secs(1), never).is_empty());
        assert_eq!(stash.len(), 1);
        assert!(release_stash(&mut stash, &gone, long, never).is_empty());
        assert!(stash.is_empty());
        // Back and no longer needing input: forgotten too.
        let mut stash = stashed(&["s1"], t0);
        let done = snap_of(vec![info("s1", SessionState::Done, "claude-work", "Work")]);
        assert!(release_stash(&mut stash, &done, t0, never).is_empty());
        assert!(stash.is_empty());
    }

    #[test]
    fn a_full_stash_sends_instead_of_dropping() {
        let now = Instant::now();
        let mut stash = HashMap::new();
        let t = |id: &str| Transition {
            session_id: id.to_string(),
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        for i in 0..STASH_MAX {
            assert!(stash_put(&mut stash, t(&format!("s{i}")), (1, 0), now).is_none());
        }
        assert_eq!(stash.len(), STASH_MAX);
        // One more session: handed back to be sent now, stash unchanged.
        let back = stash_put(&mut stash, t("one-too-many"), (1, 0), now);
        assert_eq!(back, Some(t("one-too-many")));
        assert_eq!(stash.len(), STASH_MAX);
        assert!(!stash.contains_key("one-too-many"));
        // A session already in it is replaced, not refused.
        assert!(stash_put(&mut stash, t("s0"), (2, 0), now).is_none());
        assert_eq!(stash["s0"].taken_ms, 2);
    }
    #[test]
    fn a_session_back_just_before_the_detector_forgets_it_still_gets_its_push() {
        let blocked = snap_of(vec![info(
            "s1",
            SessionState::Blocked,
            "claude-work",
            "Work",
        )]);
        let gone = snap_of(vec![]);
        // Held back at t0, long before the machine went quiet.
        let t0 = Instant::now();
        let mut stash = stashed(&["s1"], t0);
        let vanished = t0 + watch::FORGET_AFTER - Duration::from_secs(60);
        let never = |_: &str, _: &Stashed, _: Duration| -> Fate { panic!("missing") };
        assert!(release_stash(&mut stash, &gone, vanished, never).is_empty());
        // Back a second before FORGET_AFTER since it went, still blocked: delivered once.
        let back = vanished + watch::FORGET_AFTER - Duration::from_secs(1);
        let due = release_stash(&mut stash, &blocked, back, |_, _, _| Fate::Deliver);
        assert_eq!(due.len(), 1);
        assert!(stash.is_empty());
        assert!(release_stash(&mut stash, &blocked, back, |_, _, _| Fate::Deliver).is_empty());
    }

    #[test]
    fn what_events_leaves_out_is_neither_stashed_nor_sent() {
        let now = Instant::now();
        let needs = |id: &str| Transition {
            session_id: id.to_string(),
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        let finished = Transition {
            session_id: "s9".into(),
            ..transition(PushEvent::Finished, "fix-login")
        };
        let all = || vec![needs("s1"), needs("s2"), finished.clone()];
        let claims_all = |_: &str| true;
        // Held only: no generic needs-input push exists to stash, mark pushed or send.
        let mut stash = HashMap::new();
        let (go, crowded) = intake(
            all(),
            &[PushEvent::Held],
            claims_all,
            &mut stash,
            (7, 0),
            now,
        );
        assert!((go.is_empty() && crowded.is_empty()) && stash.is_empty());
        // Needs-input only: claimed ones are stashed, Finished is left out.
        let (go, crowded) = intake(
            all(),
            &[PushEvent::NeedsInput],
            claims_all,
            &mut stash,
            (7, 0),
            now,
        );
        assert!(go.is_empty() && crowded.is_empty());
        assert_eq!(stash.len(), 2);
        // Default events: the same, and Finished goes now.
        let mut stash = HashMap::new();
        let both = [PushEvent::NeedsInput, PushEvent::Finished];
        let (go, _) = intake(all(), &both, |id| id == "s1", &mut stash, (7, 0), now);
        assert_eq!(go, [needs("s2"), finished.clone()]);
        assert_eq!(stash.keys().collect::<Vec<_>>(), ["s1"]);
    }

    #[test]
    fn a_full_stash_names_only_the_pushes_it_sends() {
        let now = Instant::now();
        let needs = |id: &str| Transition {
            session_id: id.to_string(),
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        let mut stash = HashMap::new();
        for i in 0..STASH_MAX {
            assert!(stash_put(&mut stash, needs(&format!("s{i}")), (1, 0), now).is_none());
        }
        // Held only: the crowded stash is irrelevant, nothing is sent or marked.
        let (go, crowded) = intake(
            vec![needs("late")],
            &[PushEvent::Held],
            |_| true,
            &mut stash,
            (2, 0),
            now,
        );
        assert!(go.is_empty() && crowded.is_empty());
        // Needs-input on: it is sent at once, and named so the assistant marks it pushed.
        let (go, crowded) = intake(
            vec![needs("late")],
            &[PushEvent::NeedsInput],
            |_| true,
            &mut stash,
            (2, 0),
            now,
        );
        assert_eq!(go, [needs("late")]);
        assert_eq!(crowded, ["late"]);
    }

    #[test]
    fn a_held_item_is_a_needs_you_notice() {
        assert_eq!(Category::of(PushEvent::Held), Category::NeedsInput);
        let n = Notice::of(&transition(PushEvent::Held, "fix-login"), false, 1);
        assert_eq!(
            (n.event.as_str(), n.category),
            ("held", Category::NeedsInput)
        );
        let m = n.message("dev-token", false);
        assert_eq!(m["android"]["notification"]["channel_id"], "waiting");
        assert_eq!(m["android"]["priority"], "high");
        assert_eq!(m["data"]["group"], "needs_input");
        assert_eq!(m["data"]["event"], "held");
    }

    #[tokio::test]
    async fn held_follows_the_needs_you_setting() {
        let quiet = PushPrefs {
            needs_input: false,
            ..PushPrefs::default()
        };
        for (prefs, expect) in [(Some(quiet), 0), (Some(PushPrefs::default()), 1), (None, 1)] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = fleet_with(d.path(), &fake, true, prefs, |_| {});
            report(
                &state,
                vec![info("s1", SessionState::Blocked, "claude-work", "Work")],
            );
            held(&state, "s1", "fix-login").await;
            tokio::time::sleep(Duration::from_millis(200)).await;
            assert_eq!(fake.messages().len(), expect, "{prefs:?}");
            if let Some(m) = fake.messages().first() {
                assert_eq!(m["data"]["event"], "held");
            }
        }
    }

    #[tokio::test]
    async fn a_released_push_follows_the_device_settings() {
        let no_needs = PushPrefs {
            needs_input: false,
            ..PushPrefs::default()
        };
        let no_finished = PushPrefs {
            finished: false,
            ..PushPrefs::default()
        };
        for (prefs, expect) in [(no_needs, 0), (no_finished, 1)] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = fleet_with(d.path(), &fake, true, Some(prefs), |_| {});
            let snap = snap_of(vec![info(
                "s1",
                SessionState::Blocked,
                "claude-work",
                "Work",
            )]);
            let now = Instant::now();
            let mut stash = stashed(&["s1"], now);
            let due = release_stash(&mut stash, &snap, now, |_, _, _| Fate::Deliver);
            assert_eq!(due.len(), 1);
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            let Sender {
                limiter,
                dispatcher,
                ..
            } = &mut *sender;
            deliver(&state.auth, &state.push.cfg, &due, 1, limiter, dispatcher).await;
            tokio::time::sleep(Duration::from_millis(100)).await;
            assert_eq!(fake.messages().len(), expect, "{prefs:?}");
            if let Some(m) = fake.messages().first() {
                assert_eq!(m["data"]["event"], "needs_input");
                assert_eq!(m["data"]["group"], "needs_input");
                assert_eq!(m["android"]["notification"]["channel_id"], "waiting");
            }
        }
    }

    #[test]
    fn no_reminders_while_claimed_and_counted_from_the_claim_end() {
        let t0 = Instant::now();
        let w = |id: &str, since: Instant| {
            (
                Wait {
                    session_id: id.into(),
                    since,
                    baseline: false,
                },
                Transition {
                    session_id: id.into(),
                    ..transition(PushEvent::Reminder, "fix-login")
                },
            )
        };
        let ids = |v: &[(Wait, Transition)]| -> Vec<(String, Instant)> {
            v.iter()
                .map(|(w, _)| (w.session_id.clone(), w.since))
                .collect()
        };
        let mut memo = HashMap::new();
        let waits = [w("claimed", t0), w("free", t0)];
        // Claimed: left out; the other is untouched.
        let at = |s| t0 + Duration::from_secs(s);
        let out = unclaimed_waits(&waits, |id| id == "claimed", &mut memo, at(30));
        assert_eq!(ids(&out), [("free".to_string(), t0)]);
        let out = unclaimed_waits(&waits, |id| id == "claimed", &mut memo, at(90));
        assert_eq!(ids(&out), [("free".to_string(), t0)]);
        // The claim ended: the wait is back, counted from the last tick it was claimed.
        let out = unclaimed_waits(&waits, |_| false, &mut memo, at(91));
        assert_eq!(
            ids(&out),
            [("claimed".to_string(), at(90)), ("free".to_string(), t0)]
        );
        let out = unclaimed_waits(&waits, |_| false, &mut memo, at(500));
        assert_eq!(ids(&out)[0], ("claimed".to_string(), at(90)));
        // A new wait for the session (it was answered and asks again) starts afresh.
        let again = [w("claimed", at(600))];
        let out = unclaimed_waits(&again, |_| false, &mut memo, at(601));
        assert_eq!(ids(&out), [("claimed".to_string(), at(600))]);
        assert!(memo.is_empty(), "the old wait's memo is dropped");
        // Nothing waits: nothing kept.
        unclaimed_waits(&waits, |_| true, &mut memo, at(700));
        assert_eq!(memo.len(), 2);
        unclaimed_waits(&[], |_| false, &mut memo, at(701));
        assert!(memo.is_empty());
    }

    #[test]
    fn a_claimed_wait_gets_no_reminder_until_an_interval_after_the_claim() {
        use super::remind::Reminders;
        let t0 = Instant::now();
        let min = Duration::from_secs(60);
        let device = PushToken {
            token: "phone".into(),
            name: "phone".into(),
            platform: super::super::auth::Platform::Android,
            prefs: Some(PushPrefs {
                reminder_minutes: 5,
                ..PushPrefs::default()
            }),
        };
        let wait = (
            Wait {
                session_id: "s1".into(),
                since: t0,
                baseline: false,
            },
            transition(PushEvent::Reminder, "fix-login"),
        );
        let mut memo = HashMap::new();
        let mut reminders = Reminders::default();
        let mut fired = Vec::new();
        // Claimed for the first 7 minutes (past one interval), then free.
        for m in 0..=13u32 {
            let now = t0 + min * m;
            let waits = unclaimed_waits(std::slice::from_ref(&wait), |_| m <= 7, &mut memo, now);
            let only: Vec<Wait> = waits.into_iter().map(|(w, _)| w).collect();
            for due in reminders.due(now, &only, std::slice::from_ref(&device)) {
                reminders.sent(&due);
                fired.push(m);
            }
        }
        assert_eq!(
            fired,
            [12],
            "none while claimed; the first 5 minutes after it ended"
        );
    }

    /// A view reports input just now.
    fn typing(state: &FleetState) {
        state.presence_report(
            "laptop",
            presence::Report {
                focused: Some(true),
                idle_ms: 0,
            },
        );
    }

    fn needs(id: &str) -> Transition {
        Transition {
            session_id: id.into(),
            ..transition(PushEvent::NeedsInput, "fix-login")
        }
    }

    /// A fleet with pushes and a 2 s cool-off; one Android phone (current app, prefs `prefs`).
    fn quiet_fleet(dir: &std::path::Path, fake: &fake::FakeFcm) -> Arc<FleetState> {
        fleet_with(dir, fake, false, Some(PushPrefs::default()), |p| {
            p.idle_after = Duration::from_secs(2)
        })
    }

    #[tokio::test]
    async fn held_while_active_goes_after_the_cool_off() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let w = |id: &str| info(id, SessionState::Working, "claude-work", "Work");
        let b = |id: &str| info(id, SessionState::Blocked, "claude-work", "Work");
        report(&state, vec![w("waits"), w("answered")]);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await; // the baseline
        typing(&state);
        report(&state, vec![b("waits"), b("answered")]);
        tokio::time::sleep(Duration::from_millis(1200)).await;
        typing(&state);
        // Answered at the view while active: nothing is sent for it, ever.
        report(&state, vec![b("waits"), w("answered")]);
        tokio::time::sleep(Duration::from_millis(1000)).await;
        assert!(fake.messages().is_empty(), "held: {:?}", fake.events());
        fake.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            fake.events(),
            [("needs_input".to_string(), "waits".to_string())]
        );
    }

    #[tokio::test]
    async fn no_presence_pushes_as_before() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        // A view that has been idle for long is no reason to wait.
        state.presence_report(
            "laptop",
            presence::Report {
                focused: Some(true),
                idle_ms: 600_000,
            },
        );
        let w = info("s0", SessionState::Working, "claude-work", "Work");
        report(&state, vec![w]);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        let started = Instant::now();
        report(
            &state,
            vec![info("s0", SessionState::Blocked, "claude-work", "Work")],
        );
        fake.wait_for(1).await;
        assert!(started.elapsed() < Duration::from_secs(2), "not held");
        assert_eq!(fake.messages()[0]["data"]["event"], "needs_input");
    }

    #[tokio::test]
    async fn held_and_moved_wait_while_active() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        report(
            &state,
            vec![info("s1", SessionState::Blocked, "claude-work", "Work")],
        );
        typing(&state);
        held(&state, "s1", "fix-login").await;
        tokio::time::sleep(Duration::from_millis(200)).await;
        assert!(fake.messages().is_empty());
        let sender = state.push.sender.as_ref().unwrap().lock().await;
        assert_eq!(sender.held.len(), 1);
    }

    #[tokio::test]
    async fn test_push_is_never_held() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        typing(&state);
        assert!(state.owner_active());
        let tally = send_test(&state.push.cfg, &state.auth, "phone")
            .await
            .unwrap();
        assert_eq!(tally.sent, 1);
        assert_eq!(fake.messages()[0]["data"]["event"], "test");
    }

    /// The sender of `state`, with `held` holding the needs-input pushes of `ids`.
    async fn catch_up_of(state: &FleetState, ids: &[&str], now: Instant) -> Tally {
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let Sender {
            limiter,
            dispatcher,
            held,
        } = &mut *sender;
        for id in ids {
            assert!(held.hold(needs(id), now).is_none());
        }
        let due = held.release(|_| true, |_| false, |_| false);
        let mut reminders = Reminders::default();
        catch_up(
            &state.auth,
            &state.push.cfg,
            &due,
            CatchUp {
                held,
                reminders: &mut reminders,
                limiter,
                dispatcher,
            },
            1,
            now,
        )
        .await
    }

    #[tokio::test]
    async fn catch_up_over_the_cap_retries() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let t0 = Instant::now();
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            for _ in 0..watch::GLOBAL_CAP - 1 {
                assert!(sender.limiter.allow_catch_up("live-token", t0));
            }
        }
        let tally = catch_up_of(&state, &["s1", "s2", "s3"], t0).await;
        assert_eq!((tally.sent, tally.skipped), (1, 2));
        fake.wait_for(1).await;
        {
            let sender = state.push.sender.as_ref().unwrap().lock().await;
            assert_eq!(sender.held.len(), 2, "the two the cap refused stay held");
        }
        // Next ticks, once the window moved on: they go, the first one not again.
        let later = t0 + watch::GLOBAL_WINDOW;
        let tally = catch_up_of(&state, &[], later).await;
        assert_eq!(tally.sent, 2);
        fake.wait_for(3).await;
        let mut sent: Vec<String> = fake.events().into_iter().map(|(_, s)| s).collect();
        sent.sort();
        assert_eq!(sent, ["s1", "s2", "s3"]);
        let sender = state.push.sender.as_ref().unwrap().lock().await;
        assert!(sender.held.is_empty());
    }

    #[tokio::test]
    async fn only_the_first_catch_up_sounds() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let tally = catch_up_of(&state, &["s1", "s2", "s3"], Instant::now()).await;
        assert_eq!(tally.sent, 3);
        let m = fake.messages();
        let aps = |i: usize| m[i]["apns"]["payload"]["aps"].clone();
        assert_eq!(aps(0)["sound"], "default");
        assert_eq!(aps(0)["interruption-level"], "active");
        for i in 1..3 {
            assert!(aps(i).get("sound").is_none(), "{}", aps(i));
            assert_eq!(aps(i)["interruption-level"], "passive");
        }
    }

    #[test]
    fn no_reminders_while_active() {
        use super::remind::Reminders;
        let t0 = Instant::now();
        let min = Duration::from_secs(60);
        let device = PushToken {
            token: "phone".into(),
            name: "phone".into(),
            platform: super::super::auth::Platform::Android,
            prefs: Some(PushPrefs {
                reminder_minutes: 5,
                ..PushPrefs::default()
            }),
        };
        let wait = (
            Wait {
                session_id: "s1".into(),
                since: t0,
                baseline: false,
            },
            transition(PushEvent::Reminder, "fix-login"),
        );
        let mut reminders = Reminders::default();
        let mut fired = Vec::new();
        // At a view for the first 12 minutes, then away.
        for m in 0..=20u32 {
            let now = t0 + min * m;
            let waits = quiet_reminders(m <= 12, vec![wait.clone()], &mut reminders, now);
            let only: Vec<Wait> = waits.into_iter().map(|(w, _)| w).collect();
            for due in reminders.due(now, &only, std::slice::from_ref(&device)) {
                reminders.sent(&due);
                fired.push(m);
            }
        }
        assert_eq!(fired, [17], "none while active; the first 5 minutes after");
    }
}
