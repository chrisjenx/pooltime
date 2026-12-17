//! Remote push notifications (`[fleet.push]`): when a session starts needing input or finishes,
//! the fleet server sends a Firebase Cloud Messaging push to every device views registered.
//! Each owner uses their own Firebase project (`docs/push.md`). Logs carry counts and outcomes
//! only: never device tokens, access tokens or the service account.

pub mod fcm;
pub mod watch;

#[cfg(test)]
pub(crate) mod fake;

use std::collections::HashMap;
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::fcm::{Fcm, Outcome};
use self::watch::{Detector, Limiter, Transition};
use super::assistant::claims::Fate;
use super::auth::{FleetAuth, PushToken};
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

/// The rate limiter and dispatcher all pushes go through.
struct Sender {
    limiter: Limiter,
    dispatcher: Dispatcher,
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

/// One notification, before it is addressed to a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// `data.event`: `needs_input`, `finished`, `held` or `test`.
    pub event: String,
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
    /// The notice for `t`: generic wording unless `include_names`, never transcript text (the
    /// session's name is the only text of a session it carries). With
    /// names, and when the fleet's sessions span `profiles` ≥ 2 profiles, the body starts with
    /// the session's profile label ("Work · …").
    pub fn of(t: &Transition, include_names: bool, profiles: usize) -> Notice {
        let body = match (include_names, t.event) {
            (false, PushEvent::NeedsInput) => "A session needs your input".to_string(),
            (false, PushEvent::Finished) => "A session finished".to_string(),
            (false, PushEvent::Held) => "A session needs you".to_string(),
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
            session: Some(t.session_id.clone()),
        }
    }

    pub fn test() -> Notice {
        Notice {
            title: "pooltime".into(),
            body: "pooltime test notification".into(),
            event: "test".into(),
            session: None,
        }
    }

    /// The FCM `Message` for device `token`.
    pub fn message(&self, token: &str) -> Value {
        let mut data = json!({ "event": self.event });
        let mut android =
            json!({ "priority": "high", "notification": { "channel_id": "waiting" } });
        let mut apns = json!({ "payload": { "aps": { "sound": "default" } } });
        if let Some(id) = &self.session {
            data["session"] = json!(id);
            data["url"] = json!(format!("pooltime://session/{id}"));
            android["collapse_key"] = json!(id);
            android["notification"]["tag"] = json!(id);
            let collapse: String = id.chars().take(64).collect();
            apns["headers"] = json!({ "apns-collapse-id": collapse });
            apns["payload"]["aps"]["thread-id"] = json!(id);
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
        let outcome = self.fcm.send(&notice.message(&device.token)).await;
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
    /// Unix ms it was held back: only a claim that ended after this owns it.
    taken_ms: u64,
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
    taken_ms: u64,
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
/// still the push for it.
fn intake(
    all: Vec<Transition>,
    events: &[PushEvent],
    defers: impl Fn(&str) -> bool,
    stash: &mut HashMap<String, Stashed>,
    taken_ms: u64,
    now: Instant,
) -> (Vec<Transition>, Vec<String>) {
    let wanted = all
        .into_iter()
        .filter(|t| events.contains(&t.event))
        .collect();
    let (mut go, claimed) = held_back(wanted, defers);
    let mut crowded = Vec::new();
    for t in claimed {
        if let Some(t) = stash_put(stash, t, taken_ms, now) {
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
    fate: impl Fn(&str, u64, Duration) -> Fate,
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
        match fate(id, s.taken_ms, now.saturating_duration_since(s.settle_from)) {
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
fn claims(state: &FleetState, session_id: &str) -> bool {
    state
        .assistant
        .as_ref()
        .is_some_and(|a| a.defers_push(session_id))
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
        loop {
            {
                let Some(state) = weak.upgrade() else { return };
                let Some(sender) = state.push.sender.as_ref() else {
                    return;
                };
                let snap = state.snapshot();
                let now = Instant::now();
                let (mut transitions, crowded) = intake(
                    detector.next(&snap, now),
                    &cfg.events,
                    |id| claims(&state, id),
                    &mut stash,
                    now_ms(),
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
                    Some(a) => transitions.extend(release_stash(
                        &mut stash,
                        &snap,
                        now,
                        |id, taken_ms, age| a.stash_fate(id, taken_ms, age),
                    )),
                    None => stash.clear(),
                }
                if !transitions.is_empty() {
                    let mut sender = sender.lock().await;
                    let Sender {
                        limiter,
                        dispatcher,
                    } = &mut *sender;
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
    } = &mut *sender;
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
            n.message("dev-token"),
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
        let t = Notice::test().message("x");
        assert_eq!(t["data"], json!({"event": "test"}));
        assert_eq!(t["notification"]["body"], "pooltime test notification");
        assert!(t["android"].get("collapse_key").is_none());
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
            machines: vec![],
            server_capabilities: vec![],
            assistant: None,
            sessions: infos
                .into_iter()
                .map(|info| FleetSession {
                    machine: "mini-1".into(),
                    info,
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
        let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
        fake::register_phone(&auth);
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
            !claims(&state, "s0"),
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
            assert!(stash_put(&mut stash, transition, 1000, now).is_none());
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
        let due = release_stash(&mut stash, &snap, now, |id, taken, _| {
            assert_eq!(taken, 1000, "the claim is asked when the stash was taken");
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
        let never = |_: &str, _: u64, _: Duration| -> Fate {
            panic!("no one asked about a missing session")
        };
        // Gone for a while: kept, nothing asked, nothing sent.
        assert!(release_stash(&mut stash, &gone, t0 + Duration::from_secs(5), never).is_empty());
        assert!(release_stash(&mut stash, &gone, t0 + Duration::from_secs(600), never).is_empty());
        assert_eq!(stash.len(), 1);
        // Back, and needing input: its wait starts over from now (the assistant's claim is gone).
        let back = t0 + Duration::from_secs(601);
        let due = release_stash(&mut stash, &blocked, back, |_, taken, age| {
            assert_eq!((taken, age), (1000, Duration::ZERO));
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
            assert!(stash_put(&mut stash, t(&format!("s{i}")), 1, now).is_none());
        }
        assert_eq!(stash.len(), STASH_MAX);
        // One more session: handed back to be sent now, stash unchanged.
        let back = stash_put(&mut stash, t("one-too-many"), 1, now);
        assert_eq!(back, Some(t("one-too-many")));
        assert_eq!(stash.len(), STASH_MAX);
        assert!(!stash.contains_key("one-too-many"));
        // A session already in it is replaced, not refused.
        assert!(stash_put(&mut stash, t("s0"), 2, now).is_none());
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
        let never = |_: &str, _: u64, _: Duration| -> Fate { panic!("missing") };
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
        let (go, crowded) = intake(all(), &[PushEvent::Held], claims_all, &mut stash, 7, now);
        assert!((go.is_empty() && crowded.is_empty()) && stash.is_empty());
        // Needs-input only: claimed ones are stashed, Finished is left out.
        let (go, crowded) = intake(
            all(),
            &[PushEvent::NeedsInput],
            claims_all,
            &mut stash,
            7,
            now,
        );
        assert!(go.is_empty() && crowded.is_empty());
        assert_eq!(stash.len(), 2);
        // Default events: the same, and Finished goes now.
        let mut stash = HashMap::new();
        let both = [PushEvent::NeedsInput, PushEvent::Finished];
        let (go, _) = intake(all(), &both, |id| id == "s1", &mut stash, 7, now);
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
            assert!(stash_put(&mut stash, needs(&format!("s{i}")), 1, now).is_none());
        }
        // Held only: the crowded stash is irrelevant, nothing is sent or marked.
        let (go, crowded) = intake(
            vec![needs("late")],
            &[PushEvent::Held],
            |_| true,
            &mut stash,
            2,
            now,
        );
        assert!(go.is_empty() && crowded.is_empty());
        // Needs-input on: it is sent at once, and named so the assistant marks it pushed.
        let (go, crowded) = intake(
            vec![needs("late")],
            &[PushEvent::NeedsInput],
            |_| true,
            &mut stash,
            2,
            now,
        );
        assert_eq!(go, [needs("late")]);
        assert_eq!(crowded, ["late"]);
    }
}
