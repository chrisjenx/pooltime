//! Remote push notifications (`[fleet.push]`): when a session starts needing input or finishes,
//! the fleet server sends a Firebase Cloud Messaging push to every device views registered.
//! Each owner uses their own Firebase project (`docs/push.md`). Logs carry counts and outcomes
//! only: never device tokens, access tokens or the service account.

pub mod fcm;
pub mod watch;

use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::fcm::{Fcm, Outcome};
use self::watch::{Detector, Limiter, Transition};
use super::auth::{FleetAuth, PushToken};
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

/// One notification, before it is addressed to a device.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Notice {
    pub title: String,
    pub body: String,
    /// `data.event`: `needs_input`, `finished` or `test`.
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
    /// The notice for `t`: generic wording unless `include_names`, never transcript text. With
    /// names, and when the fleet's sessions span `profiles` ≥ 2 profiles, the body starts with
    /// the session's profile label ("Work · …").
    pub fn of(t: &Transition, include_names: bool, profiles: usize) -> Notice {
        let body = match (include_names, t.event) {
            (false, PushEvent::NeedsInput) => "A session needs your input".to_string(),
            (false, PushEvent::Finished) => "A session finished".to_string(),
            (true, event) => {
                let mut name: String = t.name.chars().take(NAME_MAX).collect();
                if t.name.chars().count() > NAME_MAX {
                    name.pop();
                    name.push('…');
                }
                let text = match event {
                    PushEvent::NeedsInput => format!("{name} needs your input"),
                    PushEvent::Finished => format!("{name} finished"),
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
}
