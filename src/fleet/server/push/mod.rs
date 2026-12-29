//! Remote push notifications (`[fleet.push]`): when a session starts needing its owner or finishes,
//! the fleet server sends a Firebase Cloud Messaging push to every device views registered. Each
//! owner uses their own Firebase project (`docs/push.md`). Logs carry counts and outcomes only:
//! never device tokens, access tokens or the service account.

pub mod fcm;
pub mod gate;
mod news_store;
pub mod presence;
pub mod remind;
pub mod says;
pub mod watch;

#[cfg(test)]
pub(crate) mod fake;

use std::collections::{HashMap, HashSet};
use std::sync::{Arc, Weak};
use std::time::{Duration, Instant};

use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use self::fcm::{Fcm, Outcome};
use self::gate::{Held, News, Still};
use self::remind::{Reminders, Wait};
use self::watch::{Detector, Limiter, Transition};
use super::assistant::claims::Fate;
use super::auth::FleetAuth;
pub use super::auth::PushToken;
use super::FleetState;
use crate::config::{AndroidPushCfg, PushCfg, PushEvent};
use crate::fleet::proto::{FleetSession, NewsOutcome, Snapshot};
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

/// The longest message of a session's news a push shows.
const NEWS_MAX: usize = 200;

/// `data.event` of a session's news ([`news`]). Phone apps go by the category, so ones that don't
/// know it show it as any "Needs you".
const NEWS: &str = "news";

/// What [`Limiter`] knows the tries of session `id`'s news by: apart from its flag's.
fn news_key(id: &str) -> String {
    format!("news {id}")
}

/// How long a session's news on a device keeps the session's finish and reminders from taking its place: the news
/// is what the owner should read, and usually says the same.
const NEWS_FRESH: Duration = Duration::from_secs(600);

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
    /// missing or broken, so the fleet server runs on without pushes. `held` in `events` counts as
    /// `needs_input`: it was the removed Assistant's push for the same, and whoever listed only
    /// that one still hears of sessions that need them.
    pub fn from_cfg(cfg: &PushCfg) -> Push {
        let mut cfg = cfg.clone();
        let has = |e| cfg.events.contains(&e);
        if has(PushEvent::Held) && !has(PushEvent::NeedsInput) {
            cfg.events.push(PushEvent::NeedsInput);
        }
        let sender = if cfg.enabled {
            match load(&cfg) {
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
        Push { cfg, sender }
    }

    /// Keep the news that waits in `db`, and take up what waited there when the server stopped.
    /// Without pushes of news, forget it.
    pub fn keep_news_in(mut self, db: Option<&std::path::Path>) -> Push {
        let Some(db) = db else { return self };
        let tells = self.cfg.enabled && self.cfg.events.contains(&PushEvent::NeedsInput);
        let kept = news_store::NewsStore::open(db).and_then(|s| match self.sender.as_mut() {
            _ if !tells => s.clear(),
            Some(sender) => sender.get_mut().held.keep_news_in(s),
            // The service account can't be read: it waits until that is put right.
            None => Ok(()),
        });
        if let Err(e) = kept {
            tracing::warn!(error = %format!("{e:#}"), "news won't outlast a restart: fleet.db");
        }
        self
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
/// and importance can be changed in the system settings), an FCM delivery priority and an APNs
/// interruption level. Session pushes of every kind stack together ([`Notice::group`]).
#[derive(Clone, Copy, Debug, PartialEq, Eq, Hash)]
pub enum Category {
    /// "Needs you": a session asks a question, waits for approval or has a flag up.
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

    /// Its name (`data.category` of a data-only message); the group a test or error stacks in.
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
    /// The app draws its own notifications (one per session, grouped by profile): it gets
    /// data-only messages ([`Notice::message`]). Android apps from the quiet-push change on.
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub draws: bool,
    /// The app removes a session's notification on a `clear` message ([`Notice::clear`]).
    #[serde(skip_serializing_if = "std::ops::Not::not")]
    pub clears: bool,
}

impl Default for PushPrefs {
    fn default() -> Self {
        PushPrefs {
            needs_input: true,
            finished: true,
            reminders: true,
            reminder_minutes: 15,
            draws: false,
            clears: false,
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
    /// With names, the session's name; else "pooltime" (a move push says where it went).
    pub title: String,
    /// With names, what happened ("Needs your input"); else the generic sentence.
    pub body: String,
    /// `data.event`: `needs_input`, `reminder`, `finished`, `held`, `news`, `moved`, `move_stuck`,
    /// `move_failed`, `update_failed`, `test` or `clear`.
    pub event: String,
    pub category: Category,
    pub session: Option<String>,
    /// No sound: a later push of one catch-up batch (only the first of it sounds).
    pub silent: bool,
    /// The session's name (cut to [`NAME_MAX`]), only with `include_names`.
    pub name: Option<String>,
    /// The session's profile label, only with `include_names` and a fleet of ≥ 2 profiles.
    pub profile: Option<String>,
    /// A silent message that removes the notification of `session` (or, without one, every
    /// "finished" notification) from the phone: [`Notice::clear`].
    pub clear: bool,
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

/// `name` cut to [`NAME_MAX`] characters, with `…` when it was longer.
fn cut_name(name: &str) -> String {
    let mut n: String = name.chars().take(NAME_MAX).collect();
    if name.chars().count() > NAME_MAX {
        n.pop();
        n.push('…');
    }
    n
}

impl Notice {
    /// The notice for `t`: generic wording unless `include_names`. With names the title is the
    /// session's name and the body what it needs or came to, in its own words ([`says`]: one line,
    /// credentials masked, no command's arguments), and, when the fleet's
    /// sessions span `profiles` ≥ 2 profiles, it carries the session's profile label (a
    /// subtitle, a group).
    pub fn of(t: &Transition, include_names: bool, profiles: usize) -> Notice {
        let (title, body, name, profile) = if include_names {
            let what = t.what.as_deref().and_then(says::line);
            let asks = t.says.as_deref().filter(|_| t.tells_of_question());
            let body = match (t.event, what, asks) {
                (PushEvent::Finished, ..) => {
                    let ended = if t.failed { "Failed" } else { "Finished" };
                    match &t.says {
                        Some(result) => format!("{ended}: {result}"),
                        None => ended.into(),
                    }
                }
                (PushEvent::Reminder, Some(what), _) => format!("Still needs you: {what}"),
                (PushEvent::Reminder, None, Some(asks)) => format!("Still waiting: {asks}"),
                (PushEvent::Reminder, None, None) => "Still needs your input".into(),
                (_, Some(what), Some(asks)) => format!("Needs you: {what} · {asks}"),
                (_, Some(what), None) => format!("Needs you: {what}"),
                (_, None, Some(asks)) => asks.to_owned(),
                (PushEvent::NeedsInput, None, None) => "Needs your input".into(),
                (PushEvent::Held, None, None) => "Needs you".into(),
            };
            let name = cut_name(&t.name);
            let profile = t
                .profile_label
                .clone()
                .filter(|l| profiles >= 2 && !l.trim().is_empty());
            (name.clone(), body, Some(name), profile)
        } else {
            let body = match (t.event, t.what.is_some()) {
                (PushEvent::NeedsInput, false) => "A session needs your input",
                (PushEvent::Finished, _) => "A session finished",
                (PushEvent::Held, _) | (PushEvent::NeedsInput, true) => "A session needs you",
                (PushEvent::Reminder, true) => "A session still needs you",
                (PushEvent::Reminder, false) => "A session still needs your input",
            };
            ("pooltime".to_string(), body.to_string(), None, None)
        };
        Notice {
            title,
            body,
            event: t.event.as_str().into(),
            category: Category::of(t.event),
            session: Some(t.session_id.clone()),
            silent: false,
            name,
            profile,
            clear: false,
        }
    }

    /// The notice for `n`: its message only with `include_names`, as [`Notice::of`] says of the
    /// rest.
    pub fn news(n: &News, include_names: bool, profiles: usize) -> Notice {
        let name = include_names.then(|| cut_name(&n.name));
        let profile = n
            .profile_label
            .clone()
            .filter(|l| include_names && profiles >= 2 && !l.trim().is_empty());
        Notice {
            title: name.clone().unwrap_or_else(|| "pooltime".into()),
            body: match include_names {
                true => says::line(&n.message).unwrap_or_default(),
                false => "A session has news for you".into(),
            },
            event: NEWS.into(),
            category: Category::NeedsInput,
            session: Some(n.session_id.clone()),
            silent: false,
            name,
            profile,
            clear: false,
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
            name: None,
            profile: None,
            clear: false,
        }
    }

    /// Remove session `session`'s notification from the phone (it no longer needs input, or
    /// is gone).
    pub fn clear(session: &str) -> Notice {
        Notice {
            session: Some(session.to_owned()),
            ..Notice::clear_finished()
        }
    }

    /// Remove every "finished" notification from the phone (the owner is at a view, which
    /// shows them).
    pub fn clear_finished() -> Notice {
        Notice {
            title: String::new(),
            body: String::new(),
            event: "clear".into(),
            category: Category::System,
            session: None,
            silent: true,
            name: None,
            profile: None,
            clear: true,
        }
    }

    /// The text apps that draw nothing themselves showed before titles were names: "pooltime"
    /// over "Work · fix-login needs your input" (Android notification messages have no
    /// subtitle, and an old app expects it).
    fn classic(&self) -> (String, String) {
        let Some(name) = &self.name else {
            return (self.title.clone(), self.body.clone());
        };
        let mut what = self.body.clone();
        // One of our own sentences goes on from the name, a session's own words don't.
        const OURS: [&str; 7] = [
            "Needs you",
            "Still needs you",
            "Still waiting: ",
            "Finished: ",
            "Failed: ",
            "Wants to ",
            "Wants you to ",
        ];
        let ours = self.event != NEWS
            && (["Finished", "Failed"].contains(&what.as_str())
                || OURS.iter().any(|o| what.starts_with(o)));
        let text = if !ours {
            format!("{name}: {what}")
        } else {
            if let Some(first) = what.get(..1) {
                what = first.to_lowercase() + &what[1..];
            }
            format!("{name} {what}")
        };
        let body = match &self.profile {
            Some(label) => format!("{label} · {text}"),
            None => text,
        };
        ("pooltime".into(), body)
    }

    /// The body as an app that draws nothing itself shows it ([`Notice::classic`]).
    pub fn classic_body(&self) -> String {
        self.classic().1
    }

    /// The group (Android) or thread (iOS) it stacks in: the profile label when it carries one,
    /// else `pooltime`; tests and errors stack apart (`system`).
    pub fn group(&self) -> &str {
        match (self.category, &self.profile) {
            (Category::System, _) => Category::System.key(),
            (_, Some(label)) => label,
            (_, None) => "pooltime",
        }
    }

    /// The FCM `Message` for `device`. A legacy device (an app from before categories, which
    /// registered without notification settings) has only the `waiting` channel: it gets every
    /// notice there, at high priority, as before. An Android app that draws its own
    /// notifications (`draws`) gets a data-only message. A clear goes only to apps that take it
    /// (`clears`; the caller checks).
    pub fn message(&self, device: &PushToken) -> Value {
        let token = device.token.as_str();
        if self.clear {
            return self.clear_message(token);
        }
        let legacy = device.prefs.is_none();
        let draws = device.prefs.is_some_and(|p| p.draws)
            && device.platform == super::auth::Platform::Android;
        if draws {
            return self.data_message(token);
        }
        let ios = device.platform == super::auth::Platform::Ios;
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
        let (title, body) = if legacy || !ios {
            self.classic()
        } else {
            (self.title.clone(), self.body.clone())
        };
        let alert = json!({ "title": title, "body": body });
        if !legacy {
            data["group"] = json!(self.group());
            // The kind, so an app can tell its own notifications apart (iOS clears "finished").
            data["category"] = json!(c.key());
            aps["thread-id"] = json!(self.group());
            let level = if self.silent {
                "passive"
            } else {
                c.apns_level()
            };
            aps["interruption-level"] = json!(level);
            if let (true, Some(label)) = (ios, &self.profile) {
                // The whole alert, so it reads the same whether FCM merges or replaces it.
                aps["alert"] = json!({ "title": title, "body": body, "subtitle": label });
            }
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
            "notification": alert,
            "data": data,
            "android": android,
            "apns": apns,
        })
    }

    /// For an Android app that draws its own notifications: everything in `data` (FCM data
    /// values are strings), delivered to the app even in the background.
    fn data_message(&self, token: &str) -> Value {
        let c = self.category;
        let mut data = json!({
            "event": self.event,
            "title": self.title,
            "body": self.body,
            "category": c.key(),
            "channel": c.channel(),
            "group": self.group(),
            "silent": if self.silent { "true" } else { "false" },
        });
        let mut android = json!({ "priority": c.android_priority() });
        if let Some(label) = &self.profile {
            data["profile"] = json!(label);
        }
        if let Some(id) = &self.session {
            data["session"] = json!(id);
            data["url"] = json!(format!("pooltime://session/{id}"));
            android["collapse_key"] = json!(id);
        }
        json!({ "token": token, "data": data, "android": android })
    }

    /// A clear: data only, Android `normal` priority, an APNs background push (no alert, no
    /// sound; iOS may throttle or drop it).
    fn clear_message(&self, token: &str) -> Value {
        let data = match &self.session {
            Some(id) => json!({ "event": "clear", "session": id }),
            None => json!({ "event": "clear", "scope": "finished" }),
        };
        json!({
            "token": token,
            "data": data,
            "android": { "priority": "normal" },
            "apns": {
                "headers": { "apns-push-type": "background", "apns-priority": "5" },
                "payload": { "aps": { "content-available": 1 } },
            },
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
    /// Not sent: rate limited, FCM asked to back off, or a finish that would cover recent news.
    pub skipped: usize,
}

impl Tally {
    fn add(&mut self, t: Tally) {
        self.sent += t.sent;
        self.dropped += t.dropped;
        self.failed += t.failed;
        self.skipped += t.skipped;
    }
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
    /// What each device's shade shows of each session, as far as this server sent it:
    /// (device token, session) → the kind of the last push that reached it.
    shown: HashMap<(String, String), Shown>,
    /// Where the text shown is the session's news: when the first since any other push came, and
    /// the last. Until another push takes it away; kept for [`NEWS_FRESH`] after the last.
    news: HashMap<(String, String), (Instant, Instant)>,
    /// The sessions whose question, asked and not answered yet, was pushed to some device. Not
    /// those the assistant took over, nor those whose push was lost.
    asked: HashSet<String>,
    /// The flags devices were told of, `(session, what)`, for the push loop to note
    /// ([`Detector::told`]).
    told: Vec<(String, String)>,
    /// The sessions a push said ask their owner something, likewise
    /// ([`Detector::told_question`]).
    told_questions: Vec<String>,
    /// Devices owed a "clear the finished" (the owner came to a view): retried until it goes.
    owed_finished: HashSet<String>,
    /// Failed clears per (device token, session): given up after [`CLEAR_TRIES`].
    clear_failures: HashMap<(String, String), u32>,
}

/// A clear that keeps failing (not a backoff: FCM refused it) is given up after this many tries.
const CLEAR_TRIES: u32 = 5;

/// The kind of a session's notification on a device.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Shown {
    /// Needs input or a reminder of that: removed once the session no longer needs its owner.
    Waiting,
    /// A flag alone, or a reminder of one: removed once the session shows no flag, even while its
    /// machine is offline. It may have replaced a question's or an item's, and then stays until that
    /// ends too.
    Flag,
    /// The assistant's held item ("Needs you"): removed once the item closes or the session is
    /// gone, whether or not the session waits for input (a finished session's stall).
    Item,
    /// Finished: removed when the owner comes to a view.
    Finished,
    /// A move: removed only with its session.
    Other,
}

impl Shown {
    fn of(n: &Notice) -> Shown {
        if n.event == PushEvent::Held.as_str() {
            return Shown::Item;
        }
        match n.category {
            Category::NeedsInput | Category::Reminder => Shown::Waiting,
            Category::Finished => Shown::Finished,
            Category::System => Shown::Other,
        }
    }
}

impl Dispatcher {
    pub fn new(fcm: Arc<Fcm>) -> Dispatcher {
        Dispatcher {
            fcm,
            until: None,
            step: Duration::ZERO,
            last_failure: None,
            shown: HashMap::new(),
            news: HashMap::new(),
            asked: HashSet::new(),
            told: Vec::new(),
            told_questions: Vec::new(),
            owed_finished: HashSet::new(),
            clear_failures: HashMap::new(),
        }
    }

    /// The notifications to remove now, `(device token, session)`: of sessions that no longer
    /// wait (`live` and not `waiting`), of flags no longer up (not `flagged`), of held items no
    /// longer `item_open` (with no flag up either), and of every session no longer `known` at
    /// all. Each stays until its clear is sent ([`Dispatcher::forget`]), so one a backoff or a
    /// failure held back is retried.
    fn stale(
        &self,
        waiting: impl Fn(&str) -> bool,
        live: impl Fn(&str) -> bool,
        known: impl Fn(&str) -> bool,
        item_open: impl Fn(&str) -> bool,
        flagged: impl Fn(&str) -> bool,
    ) -> Vec<(String, String)> {
        let mut out: Vec<(String, String)> = self
            .shown
            .iter()
            .filter(|((_, id), kind)| {
                !known(id)
                    || match kind {
                        Shown::Waiting => live(id) && !waiting(id),
                        Shown::Flag => !flagged(id) && !self.asked.contains(id) && !item_open(id),
                        Shown::Item => !item_open(id) && !flagged(id),
                        Shown::Finished | Shown::Other => false,
                    }
            })
            .map(|(k, _)| k.clone())
            .collect();
        out.sort();
        out
    }

    /// [`Dispatcher::stale`] by what `snap` says (`needs` is made of it) and the assistant's items.
    fn ended(
        &self,
        state: &FleetState,
        snap: &Snapshot,
        needs: &Needs<'_>,
    ) -> Vec<(String, String)> {
        let live = |id: &str| snap.sessions.iter().any(|s| s.info.session_id == id);
        self.stale(
            |id| needs.owner.contains(id),
            live,
            |id| live(id) || needs.away.contains(id),
            |id| open_item(state, snap, id),
            |id| needs.flags.contains_key(id) && !needs.early.contains(id),
        )
    }

    /// Whether `t` is a finish that would take the place of recent news on device `token`.
    fn covers_news(&self, t: &Transition, token: &str) -> bool {
        let key = (token.to_owned(), t.session_id.clone());
        let last = self.news.get(&key).map(|(_, at)| at);
        t.event == PushEvent::Finished && last.is_some_and(|at| at.elapsed() < NEWS_FRESH)
    }

    /// Whether a reminder of `session` waits, as device `token` shows news of it. Not for longer
    /// than [`NEWS_FRESH`], however much news keeps coming.
    fn news_stands(&self, session: &str, token: &str) -> bool {
        let first = self.news.get(&(token.to_owned(), session.to_owned()));
        first.is_some_and(|(at, _)| at.elapsed() < NEWS_FRESH)
    }

    /// Forget the questions told of that were answered. Offline, one may still stand.
    fn forget_answered(&mut self, needs: &Needs<'_>) {
        self.asked
            .retain(|id| needs.input.contains(id.as_str()) || needs.away.contains(id.as_str()));
    }

    /// Session `id`'s notification on device `token` is gone (or never will be cleared).
    fn forget(&mut self, token: &str, id: &str) {
        let key = (token.to_owned(), id.to_owned());
        self.shown.remove(&key);
        self.clear_failures.remove(&key);
    }

    /// The owner came to a view: the "finished" notifications are to go, from each device of
    /// `tokens` (those that take clears) until the clear reaches it.
    fn owe_finished(&mut self, tokens: impl IntoIterator<Item = String>) {
        self.shown.retain(|_, k| *k != Shown::Finished);
        self.owed_finished.extend(tokens);
    }

    fn backing_off(&self) -> bool {
        self.until.is_some_and(|u| Instant::now() < u)
    }

    /// Send `notice` to one device and handle the answer.
    pub async fn send(&mut self, auth: &FleetAuth, notice: &Notice, device: &PushToken) -> Outcome {
        let outcome = self.fcm.send(&notice.message(device)).await;
        match &outcome {
            Outcome::Sent => {
                self.step = Duration::ZERO;
                self.last_failure = None;
                if let Some(id) = &notice.session {
                    let (key, now) = ((device.token.clone(), id.clone()), Instant::now());
                    self.news
                        .retain(|_, (_, at)| now.saturating_duration_since(*at) < NEWS_FRESH);
                    if notice.event == NEWS {
                        self.news.entry(key).or_insert((now, now)).1 = now;
                    } else {
                        self.news.remove(&key);
                    }
                }
                match (&notice.session, notice.clear) {
                    // It stays, whatever becomes of the session or of a wait it took the place of.
                    (Some(id), false) if notice.event == NEWS => self.forget(&device.token, id),
                    (Some(id), false) => {
                        let key = (device.token.clone(), id.clone());
                        let kind = Shown::of(notice);
                        if kind == Shown::Finished {
                            // A clear of the finished still owed would remove this new one.
                            self.owed_finished.remove(&device.token);
                        }
                        self.shown.insert(key, kind);
                    }
                    (Some(id), true) => self.forget(&device.token, id),
                    (None, true) => {
                        self.owed_finished.remove(&device.token);
                    }
                    (None, false) => {}
                }
            }
            Outcome::Unregistered => {
                self.shown.retain(|(t, _), _| *t != device.token);
                self.news.retain(|(t, _), _| *t != device.token);
                self.clear_failures.retain(|(t, _), _| *t != device.token);
                self.owed_finished.remove(&device.token);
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
                if notice.clear {
                    self.clear_failed(&device.token, notice.session.as_deref());
                }
            }
        }
        outcome
    }
}

impl Dispatcher {
    /// Push `t` came to `outcome` on device `token`: note what its owner was told.
    fn note(&mut self, t: &Transition, token: &str, outcome: &Outcome) {
        if *outcome != Outcome::Sent {
            return;
        }
        if t.asks {
            self.asked.insert(t.session_id.clone());
        }
        if t.tells_of_question() {
            self.told_questions.push(t.session_id.clone());
        }
        if let Some(what) = &t.what {
            self.told.push((t.session_id.clone(), what.clone()));
        }
        if t.flag_alone() {
            let key = (token.to_owned(), t.session_id.clone());
            self.shown.insert(key, Shown::Flag);
        }
    }

    /// A clear to device `token` (of session `session`, or of the finished) failed: tried again
    /// on the next tick, up to [`CLEAR_TRIES`] times.
    fn clear_failed(&mut self, token: &str, session: Option<&str>) {
        let key = (token.to_owned(), session.unwrap_or_default().to_owned());
        let tries = self.clear_failures.entry(key).or_insert(0);
        *tries += 1;
        if *tries < CLEAR_TRIES {
            return;
        }
        match session {
            Some(id) => self.forget(token, id),
            None => {
                self.owed_finished.remove(token);
                self.clear_failures
                    .remove(&(token.to_owned(), String::new()));
            }
        }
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
/// may answer), in order. A flag's push is never claimed: what it asks for only the owner can do.
pub fn held_back(
    transitions: Vec<Transition>,
    defers: impl Fn(&str) -> bool,
) -> (Vec<Transition>, Vec<Transition>) {
    transitions
        .into_iter()
        .partition(|t| !(t.event == PushEvent::NeedsInput && t.asks && defers(&t.session_id)))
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

/// This tick's transitions, as far as `events` says they go at all: what goes now, and the sessions
/// whose generic push goes now because the stash had no room (the assistant is told, so a held item
/// for them does not push again). A generic needs-input push the assistant claims is stashed (a
/// flag raised in the same step goes now); one `events` leaves out is neither stashed nor sent, so
/// a held item is still the push for it. `stamps` are when it is taken and when the push path last
/// saw the sessions not waiting (its previous read), in Unix ms.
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
        let question = Transition {
            what: None,
            ..t.clone()
        };
        if stash_put(stash, question, stamps, now).is_some() {
            crowded.push(t.session_id.clone());
            go.push(t);
        } else if t.what.is_some() {
            go.push(Transition { asks: false, ..t });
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
        // Also when another session has it: the detector tells of it afresh if it comes back.
        if !watch::waits(session) {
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
/// claimed; it is cleared when that wait ends. A flag's wait is the owner's, claim or not; it
/// gives way to a question's of the same session, so each session is reminded of once.
fn unclaimed_waits(
    waits: &[(Wait, Transition)],
    claimed: impl Fn(&str) -> bool,
    memo: &mut HashMap<String, Claimed>,
    now: Instant,
) -> Vec<(Wait, Transition)> {
    let mut out = Vec::new();
    for (w, t) in waits {
        if t.what.is_some() {
            // The question's, if any, is right before it ([`Detector::waits`]).
            let asked = |(q, _): &(Wait, Transition)| q.session_id == w.session_id;
            if !out.last().is_some_and(asked) {
                out.push((w.clone(), t.clone()));
            }
            continue;
        }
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
        // Whether the owner was at a view on the previous tick.
        let mut was_active = false;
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
                // Every needs-input push that goes now (not held back for a claim, or crowded
                // out of the stash): a held item for the same stall, after a raise, must not push
                // again.
                if let Some(a) = state.assistant.as_ref() {
                    let now_going = transitions
                        .iter()
                        .filter(|t| t.event == PushEvent::NeedsInput && t.asks)
                        .map(|t| &t.session_id);
                    for id in crowded.iter().chain(now_going) {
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
                let needs = Needs::of(&snap).keep(&snap, detector.boards_away());
                {
                    let mut sender = sender.lock().await;
                    let Sender {
                        limiter,
                        dispatcher,
                        held,
                    } = &mut *sender;
                    dispatcher.forget_answered(&needs);
                    dispatcher
                        .asked
                        .extend(detector.told_by_flag().iter().cloned());
                    held.retain_news(|id| state.registry().automated(id).is_none());
                    // A flag raised during a wait goes too, unless the owner was told of the wait.
                    if cfg.events.contains(&PushEvent::NeedsInput) {
                        for t in detector.late_flags() {
                            if dispatcher.asked.contains(&t.session_id) {
                                let what = t.what.clone().unwrap_or_default();
                                dispatcher.told.push((t.session_id.clone(), what));
                                continue;
                            }
                            let same = |q: &&mut Transition| q.asks && q.session_id == t.session_id;
                            match transitions.iter_mut().find(same) {
                                Some(q) => q.what = t.what.clone(),
                                None => transitions.push(t.clone()),
                            }
                        }
                    }
                    // A flag's goes through `held` either way: a limit delays it, never drops it
                    // (but with `held` full, `min_interval` does drop it).
                    transitions.retain(|t| {
                        let hold = active || t.what.is_some();
                        if !hold || held.hold(t.clone(), now).is_some() {
                            return true; // full: it goes now
                        }
                        // A question does not wait for the next try of an older flag.
                        if t.asks {
                            limiter.retry_now(&t.session_id);
                        }
                        false
                    });
                    // One the assistant let go of late may ask something else by now.
                    transitions.iter_mut().for_each(|t| t.look(&snap));
                    // Older news must not take the place of a wait told of now.
                    for t in transitions
                        .iter()
                        .filter(|t| t.event == PushEvent::NeedsInput)
                    {
                        held.news_behind_wait(&t.session_id, now);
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
                    let live: HashSet<&str> = snap
                        .sessions
                        .iter()
                        .map(|s| s.info.session_id.as_str())
                        .collect();
                    let item_open = |id: &str| open_item(&state, &snap, id);
                    if !active && !held.is_empty() {
                        // With no cool-off a view's input says nothing.
                        let seen = |at| !cfg.idle_after.is_zero() && state.presence.input_after(at);
                        // Moves first: a session's wait, sent after, is what its entry shows.
                        let moves = held.release_moves(seen);
                        let mut tally = Tally::default();
                        for n in &moves {
                            tally.add(send_move(&state.auth, n, limiter, dispatcher).await);
                        }
                        let mut due = held.release(
                            now,
                            |t| still_waits(t, &needs, &live, item_open),
                            |id| finished_now(&snap, id),
                            seen,
                        );
                        due.iter_mut().for_each(|t| t.look(&snap));
                        let news = held.due_news(now, |id| {
                            // Offline, nobody knows.
                            let away = needs.away.contains(id);
                            away || needs.owner.contains(id) || item_open(id)
                        });
                        let count = due.len() + moves.len() + news.len();
                        // Waits first: the cap is theirs before the rest's. Finishes after the
                        // news, which they must not cover.
                        let (finishes, waits): (Vec<_>, Vec<_>) = due
                            .into_iter()
                            .partition(|t| t.event == PushEvent::Finished);
                        let profiles = profile_count(&snap);
                        let mut sounded = HashSet::new();
                        let c = CatchUp {
                            held,
                            reminders: &mut reminders,
                            limiter,
                            dispatcher,
                        };
                        tally.add(
                            catch_up(&state.auth, &cfg, &waits, c, profiles, now, &mut sounded)
                                .await,
                        );
                        let out = NewsRound {
                            held,
                            limiter,
                            dispatcher,
                            sounded: &mut sounded,
                        };
                        tally.add(send_news(&state, &snap, &news, out).await);
                        let c = CatchUp {
                            held,
                            reminders: &mut reminders,
                            limiter,
                            dispatcher,
                        };
                        tally.add(
                            catch_up(&state.auth, &cfg, &finishes, c, profiles, now, &mut sounded)
                                .await,
                        );
                        // Not for one that waits for a limit or another try: that is every tick.
                        if tally.sent > 0 {
                            tracing::info!(
                                held = count,
                                sent = tally.sent,
                                dropped = tally.dropped,
                                failed = tally.failed,
                                skipped = tally.skipped,
                                "fleet push: sent what was held"
                            );
                        }
                    }
                    // Remove from the phones what no longer matters: a wait that ended, a held
                    // item that closed (with no flag up: it took the place of that push), a
                    // session that is gone, and the finishes once the owner is at a view.
                    let gone = dispatcher.ended(&state, &snap, &needs);
                    for id in dispatcher.told_questions.drain(..) {
                        detector.told_question(&id);
                    }
                    for (id, what) in dispatcher.told.drain(..) {
                        detector.told(&id, &what);
                        if let Err(e) = state.flag_told(&id, &what) {
                            tracing::warn!("a told needs-you flag: {e:#}");
                        }
                    }
                    if active && !was_active {
                        dispatcher.owe_finished(clear_devices(&state.auth));
                    }
                    if !gone.is_empty() || !dispatcher.owed_finished.is_empty() {
                        let tally = send_clears(&state.auth, &gone, dispatcher).await;
                        if tally != Tally::default() {
                            tracing::info!(
                                sent = tally.sent,
                                dropped = tally.dropped,
                                failed = tally.failed,
                                skipped = tally.skipped,
                                "fleet push: cleared"
                            );
                        }
                    }
                }
                was_active = active;
                // Reminders follow the `needs_input` event: without it there is nothing to
                // remind of. None for a question the assistant is handling (its owner was not
                // told yet), nor while the owner is at a view.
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
                    let tally =
                        remind_round(&state, &snap, &waits, &mut reminders, &mut detector).await;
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
/// profile label, and what the session asks (as [`Notice::of`] says).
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
    if state.registry().automated(session_id).is_some() {
        return;
    }
    let snap = state.snapshot();
    let session = (snap.sessions.iter()).find(|s| s.info.session_id == session_id);
    if session.is_some_and(watch::covered) && !open_item(state, &snap, session_id) {
        return;
    }
    let profile_label = session.and_then(watch::profile_label_of);
    let transition = Transition {
        session_id: session_id.to_string(),
        name: name.to_string(),
        event: PushEvent::Held,
        profile_label,
        what: None,
        asks: false,
        says: session.and_then(says::ask),
        failed: false,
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
    held.news_behind_wait(session_id, Instant::now());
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

/// The agent of session `session_id` (the id it is reported under) has news for its owner, in its
/// own words. The views show it on the session's row until they say it was seen
/// ([`super::told_news`]), and until then it goes to the phones ([`push_news`]).
pub async fn news(state: &FleetState, session_id: &str, message: &str) -> NewsOutcome {
    let Some(message) = super::needs_you::one_line_of(message, NEWS_MAX) else {
        return NewsOutcome::Off;
    };
    if !may_tell(state, &state.snapshot(), session_id) {
        return NewsOutcome::Off;
    }
    let at = state.tell_news(session_id, &message);
    match push_news(state, session_id, message, at).await {
        NewsOutcome::Off => NewsOutcome::Shown,
        pushed => pushed,
    }
}

/// The owner saw the news of `session_id` up to that of `at`, so it goes to no phone any more.
pub async fn news_seen(state: &FleetState, session_id: &str, at: u64) {
    if let Some(sender) = state.push.sender.as_ref() {
        sender.lock().await.held.news_seen(session_id, at);
    }
}

/// One push with `message`, told at `at`, in place of what the phone shows of that session. It raises
/// no flag and gets no reminders. It waits in [`Held`] while the owner is at a view, for the
/// limits and after a failure, and goes once they left. As the flags do, it follows the `needs_input` event.
async fn push_news(state: &FleetState, session_id: &str, message: String, at: u64) -> NewsOutcome {
    let cfg = &state.push.cfg;
    let Some(sender) = state.push.sender.as_ref() else {
        return NewsOutcome::Off;
    };
    let mut sender = sender.lock().await;
    let Sender {
        limiter,
        dispatcher,
        held,
    } = &mut *sender;
    // Read under the lock: an older one would call a question the push loop just told of ended.
    let snap = state.snapshot();
    if !cfg.events.contains(&PushEvent::NeedsInput) || !may_tell(state, &snap, session_id) {
        return NewsOutcome::Off;
    }
    let Some(session) = listed(&snap, session_id) else {
        return NewsOutcome::Off;
    };
    match state.auth.push_tokens(None) {
        // Without any, a phone may be about to register again.
        Ok(d) if d.is_empty() || d.iter().any(|d| d.wants(Category::NeedsInput)) => {}
        Ok(_) => return NewsOutcome::Off,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            return NewsOutcome::Off;
        }
    }
    let n = News {
        session_id: session_id.to_owned(),
        name: watch::display_name(session),
        profile_label: watch::profile_label_of(session),
        message,
        at,
    };
    // Seen already, while this waited for the lock.
    if !state.registry().news_unseen(session_id, at) {
        return NewsOutcome::Shown;
    }
    held.hold_news(n);
    if state.owner_active() {
        return NewsOutcome::Held;
    }
    let due = [session_id.to_owned()];
    let out = NewsRound {
        held: &mut *held,
        limiter,
        dispatcher,
        sounded: &mut HashSet::new(),
    };
    let tally = send_news(state, &snap, &due, out).await;
    tracing::info!(
        sent = tally.sent,
        dropped = tally.dropped,
        failed = tally.failed,
        skipped = tally.skipped,
        "fleet push: news"
    );
    if tally.sent > 0 {
        NewsOutcome::Sent
    } else if held.has_news(session_id) {
        NewsOutcome::Held
    } else {
        NewsOutcome::Off
    }
}

/// Session `id` in `snap`, offline ones included.
fn listed<'a>(snap: &'a Snapshot, id: &str) -> Option<&'a FleetSession> {
    let mut all = snap.sessions.iter().chain(&snap.offline_sessions);
    all.find(|s| s.info.session_id == id)
}

/// Whether session `id` may tell its owner news: it is still there, and not automated.
fn may_tell(state: &FleetState, snap: &Snapshot, id: &str) -> bool {
    listed(snap, id).is_some() && state.registry().automated(id).is_none()
}

/// What a round of news works with.
struct NewsRound<'a> {
    held: &'a mut Held,
    limiter: &'a mut Limiter,
    dispatcher: &'a mut Dispatcher,
    /// The devices that this batch of pushes made a sound on.
    sounded: &'a mut HashSet<String>,
}

/// Send each device what it has not got of the news of `sessions`. What `min_interval`, a device's
/// cap or a backoff holds back goes on a later tick, and so does what failed, at longer and longer
/// intervals.
async fn send_news(
    state: &FleetState,
    snap: &Snapshot,
    sessions: &[String],
    out: NewsRound<'_>,
) -> Tally {
    let NewsRound {
        held,
        limiter,
        dispatcher,
        sounded,
    } = out;
    let mut tally = Tally::default();
    if sessions.is_empty() {
        return tally;
    }
    let mut devices = match state.auth.push_tokens(None) {
        Ok(d) => d,
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            return tally;
        }
    };
    devices.retain(|d| d.wants(Category::NeedsInput));
    let profiles = profile_count(snap);
    for id in sessions {
        let tries = news_key(id);
        let mut gone = Vec::new();
        for device in &devices {
            let now = Instant::now();
            let Some(n) = held.news_for(id, &device.token) else {
                continue;
            };
            if limiter.news_waits(&device.token, id, now)
                || limiter.retry_waits(&device.token, &tries, now)
            {
                continue;
            }
            if dispatcher.backing_off() || !limiter.allow_catch_up(&device.token, now) {
                tally.skipped += 1;
                continue;
            }
            let notice = Notice {
                silent: !sounded.insert(device.token.clone()),
                ..Notice::news(&n, state.push.cfg.include_names, profiles)
            };
            let o = dispatcher.send(&state.auth, &notice, device).await;
            count(&mut tally, &o);
            match o {
                Outcome::Sent => {
                    limiter.reached(&device.token);
                    limiter.news_sent(&device.token, id, now);
                    held.news_reached(id, &device.token, n.at);
                }
                Outcome::RetryLater(_) => {}
                Outcome::Failed(_) => {
                    limiter.give_back(&device.token);
                    limiter.flag_failed(&device.token, &tries, now);
                }
                Outcome::Unregistered => {
                    limiter.forget(&device.token);
                    gone.push(device.token.clone());
                }
            }
        }
        devices.retain(|d| !gone.contains(&d.token));
        let left: Vec<&str> = devices.iter().map(|d| d.token.as_str()).collect();
        held.settle_news(id, &left);
    }
    tally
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
        cut_name(&rec.name)
    } else {
        "A session".to_owned()
    };
    if rec.kept && rec.state == MoveStep::Done {
        return Notice {
            title: "Old copy kept".into(),
            body: format!(
                "{name} moved to {}, but its old copy stays on {}: remove it there by hand",
                rec.to, rec.from
            ),
            event: "move_kept".into(),
            category: Category::System,
            session: Some(rec.session_id.clone()),
            silent: false,
            name: None,
            profile: None,
            clear: false,
        };
    }
    if ok {
        return Notice {
            title: format!("Moved to {}", rec.to),
            body: name,
            event: "moved".into(),
            category: Category::Finished,
            session: Some(rec.session_id.clone()),
            silent: false,
            name: None,
            profile: None,
            clear: false,
        };
    }
    if let (true, false, Some(e)) = (rec.committed(), rec.target_done, rec.error.as_deref()) {
        // The error may name folders and branches: only with names on.
        let body = if include_names {
            let e = says::line(e).unwrap_or_default();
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
            name: None,
            profile: None,
            clear: false,
        };
    }
    Notice {
        title: "Move failed".into(),
        body: format!("{name} stays on {}", rec.from),
        event: "move_failed".into(),
        category: Category::System,
        session: Some(rec.session_id.clone()),
        silent: false,
        name: None,
        profile: None,
        clear: false,
    }
}

/// A move ended: "Moved to <machine>" once the target runs the session, "Old copy kept" when the
/// source's cleanup gave up, "Move stuck" while its start on the target keeps failing after the
/// commit, else "Move failed".
/// Through the same sender as every push (its backoff, not its per-event limits: moves are
/// rare and asked for). The body is the session's name (when `include_names`), never its text.
pub async fn moved(state: &FleetState, rec: &super::moves::MoveRecord) {
    let Some(sender) = state.push.sender.as_ref() else {
        return;
    };
    if state.registry().automated(&rec.session_id).is_some() {
        return;
    }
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

/// Tell the owner's phones of an update that failed, unless they are at a view (`None`: later).
/// Whether it reached any.
pub async fn update_failed(
    state: &FleetState,
    p: &crate::fleet::proto::UpdateProblem,
) -> Option<bool> {
    let sender = state.push.sender.as_ref()?;
    let mut sender = sender.lock().await;
    if state.owner_active() {
        return None;
    }
    let notice = Notice {
        title: p.title.clone(),
        body: p.body.clone(),
        event: "update_failed".into(),
        category: Category::System,
        session: None,
        silent: false,
        name: None,
        profile: None,
        clear: false,
    };
    let Sender {
        limiter,
        dispatcher,
        ..
    } = &mut *sender;
    let tally = send_move(&state.auth, &notice, limiter, dispatcher).await;
    if tally != Tally::default() {
        tracing::info!(
            sent = tally.sent,
            dropped = tally.dropped,
            failed = tally.failed,
            skipped = tally.skipped,
            "fleet push: failed update"
        );
    }
    Some(tally.sent > 0)
}

/// A move or update push to every device that wants it: through the sender's backoff, not its limits.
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
        match o {
            Outcome::Sent => limiter.reached(&device.token),
            Outcome::Unregistered => limiter.forget(&device.token),
            _ => {}
        }
        count(&mut tally, &o);
    }
    tally
}

/// Remove the notifications `gone` (device token, session) from the phones, and the "finished"
/// ones the dispatcher owes a clear: silent messages to the devices whose app takes them
/// (`clears`), outside the rate limits (they never crowd out a real push), within a backoff.
/// A clear that is skipped or fails stays due and goes on a later tick; one for a device that is
/// gone or takes no clears is forgotten.
async fn send_clears(
    auth: &FleetAuth,
    gone: &[(String, String)],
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
    let clears = |d: &&PushToken| d.prefs.is_some_and(|p| p.clears);
    let mut sends: Vec<(Notice, &PushToken)> = Vec::new();
    for (token, id) in gone {
        match devices.iter().filter(clears).find(|d| d.token == *token) {
            Some(d) => sends.push((Notice::clear(id), d)),
            None => dispatcher.forget(token, id),
        }
    }
    let mut owed: Vec<String> = dispatcher.owed_finished.iter().cloned().collect();
    owed.sort();
    for token in owed {
        match devices.iter().filter(clears).find(|d| d.token == token) {
            Some(d) => sends.push((Notice::clear_finished(), d)),
            None => {
                dispatcher.owed_finished.remove(&token);
            }
        }
    }
    for (notice, device) in sends {
        if dispatcher.backing_off() {
            tally.skipped += 1;
            continue;
        }
        let o = dispatcher.send(auth, &notice, device).await;
        count(&mut tally, &o);
    }
    tally
}

/// Whether the assistant still has an open item for session `id` (its held push still
/// matters); false without an assistant. Not one about a question that another session has on its
/// board, which is about to close.
fn open_item(state: &FleetState, snap: &Snapshot, id: &str) -> bool {
    let mut covered = snap.sessions.iter().filter(|s| watch::covered(s));
    if let Some(s) = covered.find(|s| s.info.session_id == id) {
        let a = state.assistant.as_ref();
        return a.is_some_and(|a| super::assistant::run::has_item_of_another(a, s));
    }
    state
        .assistant
        .as_ref()
        .is_some_and(|a| a.has_open_item(id))
}

/// What the sessions of a snapshot need their owner for, but for automated ones, which never
/// notify.
#[derive(Default)]
struct Needs<'a> {
    /// The live sessions that wait for input.
    input: HashSet<&'a str>,
    /// Those that need their owner at all ([`watch::needs_owner`]).
    owner: HashSet<&'a str>,
    /// What each flag says, by session: offline ones too.
    flags: HashMap<&'a str, &'a str>,
    /// The sessions whose flag is of a shell that has ended.
    ended: HashSet<&'a str>,
    /// The sessions whose flag is not pushed yet, as another just went
    /// ([`crate::fleet::proto::NeedsYou::not_before`]): what a phone shows is of that one.
    early: HashSet<&'a str>,
    /// The sessions of machines that are offline.
    away: HashSet<&'a str>,
}

impl<'a> Needs<'a> {
    fn of(snap: &'a Snapshot) -> Needs<'a> {
        let away = snap.offline_sessions.iter();
        let mut needs = Needs {
            away: away.map(|s| s.info.session_id.as_str()).collect(),
            ..Needs::default()
        };
        for s in snap.sessions.iter().chain(&snap.offline_sessions) {
            if s.info.automated.is_some() {
                continue;
            }
            if let Some(f) = &s.info.needs_you {
                needs.flags.insert(&s.info.session_id, &f.what);
                if f.ended {
                    needs.ended.insert(&s.info.session_id);
                }
                if !f.told && f.not_before.is_some_and(|t| Instant::now() < t) {
                    needs.early.insert(&s.info.session_id);
                }
            }
        }
        for s in &snap.sessions {
            if s.info.automated.is_some() {
                continue;
            }
            if !watch::needs_owner(s) {
                continue;
            }
            needs.owner.insert(&s.info.session_id);
            if watch::waits(s) {
                needs.input.insert(&s.info.session_id);
            }
        }
        needs
    }

    /// With the sessions `ids` counted as waiting too.
    fn keep(mut self, snap: &'a Snapshot, ids: &[String]) -> Needs<'a> {
        let all = snap.sessions.iter().map(|s| &s.info.session_id);
        for id in all.filter(|id| ids.contains(id)) {
            self.owner.insert(id);
            self.input.insert(id);
        }
        self
    }
}

/// Whether held wait `t` still waits on the owner: a held item while the assistant's item is
/// open (its session may have finished: a stall), a needs-input while its session waits. A
/// session that is offline or missing from the snapshot (its machine may come back) is unknown.
/// One that also tells of a flag tells of it no more once that is settled, and goes on as the
/// flag's push when only the flag still stands. So is a question another session took on its board
/// ([`Detector::next`] tells of it afresh if it comes back). A flag whose shell has ended is told of only if
/// that is started again.
fn still_waits(
    t: &mut Transition,
    needs: &Needs<'_>,
    live: &HashSet<&str>,
    item_open: impl Fn(&str) -> bool,
) -> Still {
    let id = t.session_id.as_str();
    let live = live.contains(id);
    let listed = live || needs.away.contains(id);
    let ended = needs.ended.contains(id);
    let settled = t.what.as_deref() != needs.flags.get(id).copied();
    if listed && (settled || (ended && !t.flag_alone())) {
        t.what = None;
    }
    if t.event == PushEvent::Held && item_open(id) {
        return Still::Waits;
    }
    if !t.asks && t.what.is_none() {
        return Still::Done;
    }
    if !live || ended && t.flag_alone() {
        return Still::Unknown;
    }
    if t.asks && needs.input.contains(id) {
        return Still::Waits;
    }
    if t.what.is_none() {
        return Still::Done;
    }
    t.event = PushEvent::NeedsInput;
    t.asks = false;
    Still::Waits
}

/// The devices whose app takes clears.
fn clear_devices(auth: &FleetAuth) -> Vec<String> {
    match auth.push_tokens(None) {
        Ok(d) => d
            .into_iter()
            .filter(|d| d.prefs.is_some_and(|p| p.clears))
            .map(|d| d.token)
            .collect(),
        Err(e) => {
            tracing::warn!(error = %e, "cannot read push tokens");
            Vec::new()
        }
    }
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

/// What a catch-up, or a round of reminders, works with.
struct CatchUp<'a> {
    held: &'a mut Held,
    reminders: &'a mut Reminders,
    limiter: &'a mut Limiter,
    dispatcher: &'a mut Dispatcher,
}

/// Send the held pushes `due` now that the owner left: one per session and device, past the
/// per-session interval but within each device's cap. One the cap (or a backoff) holds back
/// for a device stays held and is retried on the next tick; the rest is done with. A device's
/// reminders of the wait count from when it was told, unless one of them has reached it. A flag
/// alone also waits out `min_interval` since the device last heard of one of that session, and one
/// that failed is tried again, less and less often, since a session that works on gets no reminder.
/// Only the first push to a device in one batch sounds (`sounded`: the devices one did on).
async fn catch_up(
    auth: &FleetAuth,
    cfg: &PushCfg,
    due: &[Transition],
    c: CatchUp<'_>,
    profiles: usize,
    now: Instant,
    sounded: &mut HashSet<String>,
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
    for t in due {
        let notice = Notice::of(t, cfg.include_names, profiles);
        let mut short = false;
        for device in devices.iter().filter(|d| d.wants(notice.category)) {
            if held.reached(&t.session_id, &device.token) {
                continue;
            }
            if dispatcher.covers_news(t, &device.token) {
                // Nor later, should another device keep it held.
                held.mark_reached(&t.session_id, &device.token);
                tally.skipped += 1;
                continue;
            }
            let too_soon = (t.what.is_some()
                && limiter.retry_waits(&device.token, &t.session_id, now))
                || (t.flag_alone() && limiter.flag_waits(&device.token, &t.session_id, now));
            if too_soon {
                short = true;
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
            dispatcher.note(t, &device.token, &o);
            if o == Outcome::Sent {
                limiter.reached(&device.token);
                reminders.told(&device.token, &t.session_id, now);
                if t.what.is_some() {
                    limiter.flag_sent(&device.token, &t.session_id, now);
                }
            }
            if matches!(o, Outcome::Failed(_)) {
                limiter.give_back(&device.token);
            }
            match o {
                Outcome::RetryLater(_) => short = true,
                Outcome::Unregistered => limiter.forget(&device.token),
                Outcome::Failed(_) if t.what.is_some() => {
                    limiter.flag_failed(&device.token, &t.session_id, now);
                    short = true;
                }
                _ => held.mark_reached(&t.session_id, &device.token),
            }
            count(&mut tally, &o);
        }
        if !short {
            held.sent(&t.session_id, t.event);
        }
    }
    tally
}

/// [`remind`], and note which questions that told the owner of: before the next look, as one may be
/// on another session's board by then.
async fn remind_round(
    state: &FleetState,
    snap: &Snapshot,
    waits: &[(Wait, Transition)],
    reminders: &mut Reminders,
    detector: &mut Detector,
) -> Tally {
    let Some(sender) = state.push.sender.as_ref() else {
        return Tally::default();
    };
    let mut sender = sender.lock().await;
    let Sender {
        limiter,
        dispatcher,
        held,
    } = &mut *sender;
    let c = CatchUp {
        held,
        reminders,
        limiter,
        dispatcher,
    };
    let tally = remind(&state.auth, &state.push.cfg, waits, c, profile_count(snap)).await;
    for id in dispatcher.told_questions.drain(..) {
        detector.reminded(&id);
    }
    tally
}

/// Send the reminders that are due for `waits` (each with its reminder transition).
async fn remind(
    auth: &FleetAuth,
    cfg: &PushCfg,
    waits: &[(Wait, Transition)],
    c: CatchUp<'_>,
    profiles: usize,
) -> Tally {
    let CatchUp {
        held,
        reminders,
        limiter,
        dispatcher,
    } = c;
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
        // Nor does one take the place of news that just came: it is due again once that has stood.
        if dispatcher.news_stands(&t.session_id, &device.token) {
            continue;
        }
        let notice = Notice::of(t, cfg.include_names, profiles);
        let o = dispatcher.send(auth, &notice, device).await;
        dispatcher.note(t, &device.token, &o);
        if o == Outcome::Sent {
            limiter.reached(&device.token);
            held.reminded(t, &device.token);
            reminders.reached(&due);
        }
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
            if dispatcher.covers_news(t, &device.token) {
                tally.skipped += 1;
                continue;
            }
            if dispatcher.backing_off()
                || !limiter.allow(&device.token, &t.session_id, t.event, Instant::now())
            {
                tally.skipped += 1;
                continue;
            }
            let o = dispatcher.send(auth, &notice, device).await;
            dispatcher.note(t, &device.token, &o);
            match o {
                Outcome::Sent => limiter.reached(&device.token),
                Outcome::Failed(_) => limiter.give_back(&device.token),
                _ => {}
            }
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

    fn device_on(
        token: &str,
        platform: super::super::auth::Platform,
        prefs: Option<PushPrefs>,
    ) -> PushToken {
        PushToken {
            token: token.into(),
            name: "phone".into(),
            platform,
            prefs,
        }
    }

    /// An Android app from before categories.
    fn legacy(token: &str) -> PushToken {
        device_on(token, super::super::auth::Platform::Android, None)
    }

    /// An Android app with categories that draws nothing itself.
    fn current(token: &str) -> PushToken {
        device_on(
            token,
            super::super::auth::Platform::Android,
            Some(PushPrefs::default()),
        )
    }

    fn device(token: &str, legacy_app: bool) -> PushToken {
        if legacy_app {
            legacy(token)
        } else {
            current(token)
        }
    }

    /// An Android app that draws its own notifications and takes clears.
    fn drawing(token: &str) -> PushToken {
        device_on(
            token,
            super::super::auth::Platform::Android,
            Some(PushPrefs {
                draws: true,
                clears: true,
                ..PushPrefs::default()
            }),
        )
    }

    fn iphone(token: &str) -> PushToken {
        device_on(
            token,
            super::super::auth::Platform::Ios,
            Some(PushPrefs {
                clears: true,
                ..PushPrefs::default()
            }),
        )
    }

    fn transition(event: PushEvent, name: &str) -> Transition {
        Transition {
            session_id: "a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c".into(),
            name: name.into(),
            event,
            profile_label: None,
            what: None,
            asks: event == PushEvent::NeedsInput,
            says: None,
            failed: false,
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
            ssh_sessions: Vec::new(),
            start_on: None,
            update_problem: None,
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
            Notice::of(&t, true, profile_count(&snap)).classic_body(),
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
            Notice::of(&t, true, 2).classic_body(),
            "Work · fix-login needs your input"
        );
        let t = labelled(PushEvent::Finished, "fix-login", "Personal");
        assert_eq!(
            Notice::of(&t, true, 2).classic_body(),
            "Personal · fix-login finished"
        );
        // A session from an old agent has no profile: no prefix.
        let t = transition(PushEvent::Finished, "fix-login");
        assert_eq!(Notice::of(&t, true, 2).classic_body(), "fix-login finished");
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
            n.message(&legacy("dev-token")),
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
        let t = Notice::test().message(&legacy("x"));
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
            let m = n.message(&current("dev-token"));
            assert_eq!(m["android"]["notification"]["channel_id"], channel);
            assert_eq!(m["android"]["priority"], prio);
            // One stack for every session push (per profile with names); tests and errors apart.
            let group = if c == Category::System {
                "system"
            } else {
                "pooltime"
            };
            assert_eq!(m["data"]["group"], group, "the app groups by it");
            assert_eq!(m["apns"]["payload"]["aps"]["thread-id"], group);
            assert_eq!(m["apns"]["payload"]["aps"]["interruption-level"], level);
        }
        assert_eq!(Category::of(PushEvent::NeedsInput), Category::NeedsInput);
        assert_eq!(Category::of(PushEvent::Reminder), Category::Reminder);
        assert_eq!(Category::of(PushEvent::Finished), Category::Finished);
        assert_eq!(Notice::test().category, Category::System);
        let r = Notice::of(&transition(PushEvent::Reminder, "fix-login"), true, 1);
        assert_eq!(
            (r.category, r.event.as_str(), r.classic_body().as_str()),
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
        let m = n.message(&current("dev-token"));
        assert_eq!(m["android"]["priority"], "normal");
        assert_eq!(m["android"]["notification"]["channel_id"], "finished");
        let aps = &m["apns"]["payload"]["aps"];
        assert_eq!(aps["interruption-level"], "passive");
        assert!(aps.get("sound").is_none(), "silent: {aps}");
        // The others keep their sound.
        let m =
            Notice::of(&transition(PushEvent::NeedsInput, "x"), false, 1).message(&current("t"));
        assert_eq!(m["apns"]["payload"]["aps"]["sound"], "default");
    }

    #[test]
    fn legacy_device_keeps_the_waiting_channel() {
        // A device that registered without prefs (an app from before categories) gets today's
        // message whatever the category: one `waiting` channel, high priority, its old thread.
        for e in [PushEvent::NeedsInput, PushEvent::Finished] {
            let m = Notice::of(&transition(e, "x"), false, 1).message(&legacy("t"));
            assert_eq!(m["android"]["notification"]["channel_id"], "waiting");
            assert_eq!(m["android"]["priority"], "high");
            assert!(m["data"].get("group").is_none());
            let aps = &m["apns"]["payload"]["aps"];
            assert_eq!(aps["thread-id"], ID);
            assert!(aps.get("interruption-level").is_none());
            assert_eq!(aps["sound"], "default");
        }
        let t = Notice::test().message(&legacy("t"));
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
                let m = Notice::of(&transition(e, "x"), false, 1).message(&device("t", legacy));
                assert_eq!(m["android"]["collapse_key"], ID);
                assert_eq!(m["android"]["notification"]["tag"], ID);
                assert_eq!(m["apns"]["headers"]["apns-collapse-id"], ID);
                assert_eq!(m["data"]["session"], ID);
            }
        }
    }

    #[test]
    fn bodies_are_generic_unless_names_are_included() {
        let f = |e, name: &str, names| Notice::of(&transition(e, name), names, 1).classic_body();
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
                reminder_minutes: 15,
                draws: false,
                clears: false,
            }
        );
        // Older apps send neither capability, and a stored or echoed one without them reads
        // the same as before (both are left out while false).
        assert_eq!(
            serde_json::to_value(PushPrefs::default()).unwrap(),
            json!({"needs_input": true, "finished": true, "reminders": true, "reminder_minutes": 15})
        );
        let new: PushPrefs =
            serde_json::from_value(json!({"draws": true, "clears": true})).unwrap();
        assert!(new.draws && new.clears);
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
        assert_eq!(f(true).classic_body(), "fix-login needs you");
        assert_eq!(
            (f(true).title.as_str(), f(true).body.as_str()),
            ("fix-login", "Needs you")
        );
        assert_eq!(f(true).event, "held");
        assert_eq!(f(false).title, "pooltime");
        // The name is cut like the generic ones.
        let long = "n".repeat(80);
        let body = Notice::of(&transition(PushEvent::Held, &long), true, 1).classic_body();
        assert_eq!(body.chars().count(), NAME_MAX + " needs you".len());
        assert!(body.contains('…'));
    }

    #[test]
    fn held_notice_follows_the_profile_label_rule() {
        let t = labelled(PushEvent::Held, "fix-login", "Work");
        assert_eq!(
            Notice::of(&t, true, 2).classic_body(),
            "Work · fix-login needs you"
        );
        assert_eq!(
            Notice::of(&t, true, 1).classic_body(),
            "fix-login needs you"
        );
        assert_eq!(
            Notice::of(&t, true, 0).classic_body(),
            "fix-login needs you"
        );
        // The generic text never names the profile.
        assert_eq!(
            Notice::of(&t, false, 2).classic_body(),
            "A session needs you"
        );
        // No label (an old agent): no prefix.
        let t = transition(PushEvent::Held, "fix-login");
        assert_eq!(
            Notice::of(&t, true, 2).classic_body(),
            "fix-login needs you"
        );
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
            ssh_sessions: Vec::new(),
            start_on: None,
            update_problem: None,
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
    async fn an_automated_session_sends_no_held_or_moved_push() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |_| {});
        report(
            &state,
            vec![
                info("s1", SessionState::Blocked, "claude-work", "Work"),
                info("s2", SessionState::Blocked, "claude-work", "Work"),
            ],
        );
        state.tag("s1", Some(Default::default())).unwrap();
        let rec = |id: &str| -> crate::fleet::server::moves::MoveRecord {
            serde_json::from_value(serde_json::json!({
                "id": "m1", "session_id": id, "from": "mini-1", "to": "mini-2", "state": "done",
                "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
            }))
            .unwrap()
        };
        held(&state, "s1", "worker").await;
        moved(&state, &rec("s1")).await;
        // Sent in order: anything for s1 would be here before these.
        held(&state, "s2", "mine").await;
        moved(&state, &rec("s2")).await;
        fake.wait_for(2).await;
        let sessions: Vec<_> = fake
            .messages()
            .iter()
            .map(|m| m["data"]["session"].clone())
            .collect();
        assert_eq!(sessions, ["s2", "s2"]);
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

    /// A server whose config still has the removed Assistant on, at `safe`: whichever of the two
    /// events it lists, a question is pushed at once, and once.
    #[tokio::test]
    async fn the_old_assistants_config_holds_no_push_back() {
        use PushEvent::{Finished, Held, NeedsInput};
        for events in [vec![NeedsInput, Held], vec![Held], vec![Finished, Held]] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let mut push = fake.cfg(d.path());
            push.events = events.clone();
            let cfg = crate::config::FleetCfg {
                push,
                assistant: AssistantCfg {
                    enabled: true,
                    default_level: crate::config::Level::Safe,
                    ..AssistantCfg::default()
                },
                ..Default::default()
            };
            let hosted = crate::fleet::server::Hosted::open(d.path(), &cfg).unwrap();
            fake::register_phone_with(&hosted.auth, None);
            let state = FleetState::new(hosted.auth, hosted.settings);
            s0(&state, SessionState::Working);
            state.start_push();
            tokio::time::sleep(Duration::from_millis(400)).await; // the baseline
            s0(&state, SessionState::Blocked);
            assert!(!claims(&state, "s0", None));
            fake.wait_for(1).await;
            a_tick().await;
            let sent = [("needs_input".to_string(), "s0".to_string())];
            assert_eq!(fake.events(), sent, "{events:?}");
        }
    }

    /// Only `held` stands for it: a list with neither stays without questions.
    #[test]
    fn held_counts_as_needs_input() {
        use PushEvent::{Finished, Held, NeedsInput};
        for (listed, counts) in [
            (vec![Held], vec![Held, NeedsInput]),
            (vec![Held, NeedsInput], vec![Held, NeedsInput]),
            (vec![Finished], vec![Finished]),
            (vec![], vec![]),
        ] {
            let cfg = PushCfg {
                events: listed,
                ..PushCfg::default()
            };
            assert_eq!(Push::from_cfg(&cfg).cfg.events, counts);
        }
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
    fn what_waits_for_the_assistants_word_stays_while_the_board_asks() {
        let at = |live, waiting| {
            let mut s = info("s1", SessionState::Working, "claude-work", "Work");
            s.board = Some(crate::fleet::proto::SessionBoard {
                live,
                waiting,
                ..Default::default()
            });
            snap_of(vec![s])
        };
        let t0 = Instant::now();
        for (live, waiting, stays) in [(true, 1, true), (true, 0, false), (false, 1, false)] {
            let mut stash = stashed(&["s1"], t0);
            let due = release_stash(&mut stash, &at(live, waiting), t0, |_, _, _| Fate::Wait);
            assert!(due.is_empty());
            assert_eq!(stash.len(), usize::from(stays), "{live} {waiting}");
        }
        let mut stash = stashed(&["s1"], t0);
        let due = release_stash(&mut stash, &at(true, 1), t0, |_, _, _| Fate::Deliver);
        assert_eq!(due.len(), 1);
    }

    #[test]
    fn what_waits_to_be_told_goes_once_another_session_has_the_question() {
        let at = |covered: bool| {
            let mut s = info("s1", SessionState::Blocked, "claude-work", "Work");
            s.with = covered.then(crate::fleet::proto::With::default);
            snap_of(vec![s])
        };
        // For the assistant's word.
        let t0 = Instant::now();
        let later = t0 + Duration::from_secs(60);
        let mut stash = stashed(&["s1"], t0);
        let never = |_: &str, _: &Stashed, _: Duration| -> Fate { panic!("not the owner's now") };
        assert!(release_stash(&mut stash, &at(true), later, never).is_empty());
        assert!(stash.is_empty(), "told of afresh if it comes back");
        // For the owner to leave their view: a flag told of with it goes on alone.
        let live = HashSet::from(["s1"]);
        for flag in [None, Some(PLUG)] {
            let mut snap = at(true);
            snap.sessions[0].info.needs_you = flag.map(|what| crate::fleet::proto::NeedsYou {
                what: what.into(),
                ..Default::default()
            });
            let mut t = Transition {
                session_id: "s1".into(),
                asks: true,
                what: flag.map(str::to_owned),
                ..transition(PushEvent::NeedsInput, "fix-login")
            };
            let still = still_waits(&mut t, &Needs::of(&snap), &live, |_| false);
            match flag {
                None => assert_eq!(still, Still::Done),
                Some(_) => {
                    assert_eq!(still, Still::Waits);
                    assert!(t.flag_alone());
                }
            }
        }
        // What a phone shows of it goes.
        assert!(Needs::of(&at(true)).owner.is_empty());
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
        let m = n.message(&current("dev-token"));
        assert_eq!(m["android"]["notification"]["channel_id"], "waiting");
        assert_eq!(m["android"]["priority"], "high");
        assert_eq!(m["data"]["group"], "pooltime");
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
                assert_eq!(m["data"]["group"], "pooltime");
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
                    paused: false,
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
                paused: false,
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
                view: None,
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
    async fn a_failed_update_is_told_once_and_not_while_at_a_view() {
        use crate::fleet::proto::{MachineReport, MachineUpdate, UpdateState};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let mut state = quiet_fleet(d.path(), &fake);
        let only = Arc::get_mut(&mut state).unwrap();
        only.settings.first_turn_after = Duration::ZERO;
        let says = |name: &str, attempt: u64, now: UpdateState| {
            let r = MachineReport {
                machine: name.into(),
                pooltime_version: Some("1.20.0".into()),
                update: Some(MachineUpdate {
                    auto_update: true,
                    state: now,
                    attempt_ms: Some(attempt),
                    detail: Some("/private/path is missing".into()),
                    ..Default::default()
                }),
                ..Default::default()
            };
            state.registry().report(name, r, Instant::now());
        };
        says("mini-1", 1, UpdateState::Behind);
        says("mini-2", 1, UpdateState::Behind);
        let mut changed = state.changed.subscribe();
        typing(&state);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(300)).await;
        assert_eq!(state.rollout_status().turn.as_deref(), Some("mini-1"));
        changed.borrow_and_update();
        says("mini-1", 2, UpdateState::Failed);
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(changed.has_changed().unwrap(), "views are told");
        let json: Value = serde_json::from_str(&state.snapshot_json()).unwrap();
        assert_eq!(json["update_problem"]["machine"], "mini-1");
        assert_eq!(json["update_problem"]["waiting"], json!(["mini-2"]));
        assert!(fake.messages().is_empty(), "held: {:?}", fake.events());
        fake.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        let sent = fake.messages();
        assert_eq!(sent.len(), 1, "{:?}", fake.events());
        let text = sent[0].to_string();
        let v = env!("CARGO_PKG_VERSION");
        assert!(
            text.contains(&format!("mini-1: update to {v} failed")),
            "{text}"
        );
        assert!(
            text.contains("Still on 1.20.0. 1 other machine waits."),
            "{text}"
        );
        assert!(text.contains("update_failed"), "{text}");
        assert!(!text.contains("/private/path"), "{text}");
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
                view: None,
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
        let due = held.release(now, |_| Still::Waits, |_| false, |_| false);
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
            &mut HashSet::new(),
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
                paused: false,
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

    fn named(event: PushEvent, label: &str, profiles: usize) -> Notice {
        Notice::of(&labelled(event, "fix-login", label), true, profiles)
    }

    #[test]
    fn one_tag_per_session_across_categories() {
        for event in [
            PushEvent::NeedsInput,
            PushEvent::Reminder,
            PushEvent::Finished,
            PushEvent::Held,
        ] {
            for names in [true, false] {
                let n = Notice::of(&labelled(event, "fix-login", "Work"), names, 2);
                let m = n.message(&current("t"));
                assert_eq!(m["android"]["notification"]["tag"], ID, "{event:?}");
                assert_eq!(m["android"]["collapse_key"], ID);
                let group = if names { "Work" } else { "pooltime" };
                assert_eq!(m["data"]["group"], group, "one stack whatever the kind");
                let m = n.message(&iphone("t"));
                assert_eq!(m["apns"]["headers"]["apns-collapse-id"], ID);
                assert_eq!(m["apns"]["payload"]["aps"]["thread-id"], group);
                let m = n.message(&drawing("t"));
                assert_eq!(m["android"]["collapse_key"], ID);
                assert_eq!(m["data"]["session"], ID);
                assert_eq!(m["data"]["group"], group);
            }
        }
        // Tests and errors stack apart.
        assert_eq!(Notice::test().group(), "system");
    }

    #[test]
    fn named_title_and_profile_subtitle() {
        let n = named(PushEvent::NeedsInput, "Work", 2);
        assert_eq!(
            (n.title.as_str(), n.body.as_str(), n.profile.as_deref()),
            ("fix-login", "Needs your input", Some("Work"))
        );
        // iOS: the name as title, the profile as subtitle, one thread per profile.
        let m = n.message(&iphone("t"));
        assert_eq!(
            m["notification"],
            json!({"title": "fix-login", "body": "Needs your input"})
        );
        let aps = &m["apns"]["payload"]["aps"];
        assert_eq!(
            aps["alert"],
            json!({"title": "fix-login", "body": "Needs your input", "subtitle": "Work"})
        );
        assert_eq!(aps["thread-id"], "Work");
        // An Android app that draws nothing itself keeps today's text (no subtitle there).
        let m = n.message(&current("t"));
        assert_eq!(
            m["notification"],
            json!({"title": "pooltime", "body": "Work · fix-login needs your input"})
        );
        assert_eq!(m["data"]["group"], "Work");
        // One profile: no label anywhere.
        let n = named(PushEvent::Finished, "Work", 1);
        assert_eq!(n.profile, None);
        let m = n.message(&iphone("t"));
        assert!(m["apns"]["payload"]["aps"].get("alert").is_none());
        assert_eq!(m["apns"]["payload"]["aps"]["thread-id"], "pooltime");
        assert_eq!(m["notification"]["title"], "fix-login");
        assert_eq!(m["notification"]["body"], "Finished");
        // The name is cut at 60 characters.
        let long = "n".repeat(80);
        let n = Notice::of(&transition(PushEvent::Reminder, &long), true, 1);
        assert_eq!(n.title.chars().count(), NAME_MAX);
        assert!(n.title.ends_with('…'));
        assert_eq!(n.body, "Still needs your input");
    }

    #[test]
    fn with_names_a_push_says_what_is_needed() {
        use PushEvent::{Finished, Held, NeedsInput, Reminder};
        const FLAG: Option<&str> = Some("Plug in your iPhone");
        const ASK: Option<&str> = Some("Which one? +2 more");
        const DONE: Option<&str> = Some("All tests pass.");
        for (event, what, says, body, classic) in [
            (
                NeedsInput,
                None,
                ASK,
                "Which one? +2 more",
                "fix-login: Which one? +2 more",
            ),
            (
                NeedsInput,
                None,
                Some("Wants to run git push"),
                "Wants to run git push",
                "fix-login wants to run git push",
            ),
            (
                NeedsInput,
                FLAG,
                None,
                "Needs you: Plug in your iPhone",
                "fix-login needs you: Plug in your iPhone",
            ),
            (
                NeedsInput,
                FLAG,
                ASK,
                "Needs you: Plug in your iPhone · Which one? +2 more",
                "fix-login needs you: Plug in your iPhone · Which one? +2 more",
            ),
            (
                Held,
                None,
                ASK,
                "Which one? +2 more",
                "fix-login: Which one? +2 more",
            ),
            (
                Reminder,
                None,
                ASK,
                "Still waiting: Which one? +2 more",
                "fix-login still waiting: Which one? +2 more",
            ),
            (
                Reminder,
                FLAG,
                ASK,
                "Still needs you: Plug in your iPhone",
                "fix-login still needs you: Plug in your iPhone",
            ),
            (
                Finished,
                None,
                DONE,
                "Finished: All tests pass.",
                "fix-login finished: All tests pass.",
            ),
        ] {
            let t = Transition {
                what: what.map(str::to_owned),
                says: says.map(str::to_owned),
                ..transition(event, "fix-login")
            };
            let n = Notice::of(&t, true, 1);
            assert_eq!((n.title.as_str(), n.body.as_str()), ("fix-login", body));
            assert_eq!(n.classic_body(), classic);
            // Without names, none of it leaves the server.
            let n = Notice::of(&t, false, 1);
            for d in [legacy("t"), current("t"), iphone("t"), drawing("t")] {
                let m = n.message(&d).to_string();
                let told = ["fix-login", "iPhone", "Which", "git", "tests"];
                assert!(!told.iter().any(|w| m.contains(w)), "{m}");
            }
        }
        let flag_only = Transition {
            what: FLAG.map(str::to_owned),
            asks: false,
            says: ASK.map(str::to_owned),
            ..transition(NeedsInput, "fix-login")
        };
        assert_eq!(
            Notice::of(&flag_only, true, 1).body,
            "Needs you: Plug in your iPhone"
        );
        let failed = Transition {
            failed: true,
            says: Some("The build broke".into()),
            ..transition(Finished, "fix-login")
        };
        assert_eq!(Notice::of(&failed, true, 1).body, "Failed: The build broke");
    }

    #[test]
    fn a_flag_and_news_hide_credentials() {
        let t = Transition {
            what: Some("Check token=FAKE1234".into()),
            asks: false,
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        assert_eq!(Notice::of(&t, true, 1).body, "Needs you: Check token=•••");
        let n = News {
            session_id: "s1".into(),
            name: "fix-login".into(),
            profile_label: None,
            message: "Made ghp_FAKEFAKEFAKE".into(),
            at: 1,
        };
        assert_eq!(Notice::news(&n, true, 1).body, "Made ghp_•••");
    }

    #[test]
    fn generic_text_never_names_the_profile_in_any_format() {
        for event in [PushEvent::NeedsInput, PushEvent::Finished, PushEvent::Held] {
            let n = Notice::of(&labelled(event, "fix-login", "Work"), false, 3);
            assert_eq!(n.profile, None);
            for d in [legacy("t"), current("t"), iphone("t"), drawing("t")] {
                let m = n.message(&d).to_string();
                assert!(!m.contains("Work"), "{m}");
                assert!(!m.contains("fix-login"), "{m}");
            }
            let m = n.message(&drawing("t"));
            assert!(m["data"].get("profile").is_none());
            assert_eq!(m["data"]["group"], "pooltime");
            assert_eq!(m["data"]["title"], "pooltime");
            assert_eq!(
                n.message(&iphone("t"))["apns"]["payload"]["aps"]["thread-id"],
                "pooltime"
            );
        }
    }

    #[test]
    fn draws_device_gets_data_only() {
        let n = named(PushEvent::NeedsInput, "Work", 2);
        assert_eq!(
            n.message(&drawing("dev-token")),
            json!({
                "token": "dev-token",
                "data": {
                    "event": "needs_input", "session": ID,
                    "url": format!("pooltime://session/{ID}"),
                    "title": "fix-login", "body": "Needs your input", "profile": "Work",
                    "category": "needs_input", "channel": "waiting", "group": "Work",
                    "silent": "false",
                },
                "android": {"priority": "high", "collapse_key": ID},
            })
        );
        let quiet = Notice {
            silent: true,
            ..Notice::of(&transition(PushEvent::Finished, "x"), false, 1)
        };
        let m = quiet.message(&drawing("t"));
        assert_eq!(m["data"]["silent"], "true");
        assert_eq!(m["data"]["channel"], "finished");
        assert_eq!(m["android"]["priority"], "normal");
        assert!(m.get("notification").is_none() && m.get("apns").is_none());
        // Every data value is a string, as FCM requires.
        assert!(m["data"]
            .as_object()
            .unwrap()
            .values()
            .all(Value::is_string));
        // `draws` is for Android: an iOS app that set it still gets alerts.
        let mut ios = iphone("t");
        ios.prefs = ios.prefs.map(|p| PushPrefs { draws: true, ..p });
        assert!(n.message(&ios).get("notification").is_some());
    }

    #[test]
    fn clear_is_background_and_silent() {
        let background = json!({
            "headers": {"apns-push-type": "background", "apns-priority": "5"},
            "payload": {"aps": {"content-available": 1}},
        });
        for d in [drawing("t"), iphone("t")] {
            assert_eq!(
                Notice::clear("s1").message(&d),
                json!({
                    "token": "t",
                    "data": {"event": "clear", "session": "s1"},
                    "android": {"priority": "normal"},
                    "apns": background,
                })
            );
            assert_eq!(
                Notice::clear_finished().message(&d),
                json!({
                    "token": "t",
                    "data": {"event": "clear", "scope": "finished"},
                    "android": {"priority": "normal"},
                    "apns": background,
                })
            );
        }
    }

    /// Registers another device of view `phone`.
    fn add_device(state: &FleetState, token: &str, platform: Platform, prefs: Option<PushPrefs>) {
        let phone = super::super::auth::Principal {
            role: super::super::auth::Role::View,
            name: "phone".into(),
        };
        state
            .auth
            .push_register(&phone, token, platform, prefs.as_ref())
            .unwrap();
    }

    use super::super::auth::Platform;

    /// The messages that went to device `token`.
    fn to(fake: &fake::FakeFcm, token: &str) -> Vec<Value> {
        fake.messages()
            .into_iter()
            .filter(|m| m["token"] == token)
            .collect()
    }

    /// A fleet whose phone is a legacy app (`live-token`) and another phone's app draws and
    /// clears (`new-token`); a 2 s cool-off.
    async fn two_phones(dir: &std::path::Path, fake: &fake::FakeFcm) -> Arc<FleetState> {
        let state = fleet_with(dir, fake, false, None, |p| {
            p.idle_after = Duration::from_secs(2);
            p.include_names = true;
        });
        add_device(
            &state,
            "new-token",
            Platform::Android,
            Some(PushPrefs {
                draws: true,
                clears: true,
                ..PushPrefs::default()
            }),
        );
        state
    }

    #[tokio::test]
    async fn formats_per_device() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = two_phones(d.path(), &fake).await;
        report(
            &state,
            vec![info("s0", SessionState::Working, "claude-work", "Work")],
        );
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        report(
            &state,
            vec![info("s0", SessionState::Blocked, "claude-work", "Work")],
        );
        fake.wait_for(2).await;
        let old = &to(&fake, "live-token")[0];
        assert_eq!(old["notification"]["title"], "pooltime");
        assert_eq!(old["notification"]["body"], "fix-login needs your input");
        assert_eq!(old["android"]["notification"]["channel_id"], "waiting");
        let new = &to(&fake, "new-token")[0];
        assert!(new.get("notification").is_none(), "{new}");
        assert_eq!(new["data"]["title"], "fix-login");
        assert_eq!(new["data"]["body"], "Needs your input");
        assert_eq!(new["data"]["group"], "pooltime", "one profile: no label");
    }

    #[tokio::test]
    async fn stop_waiting_sends_clear() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = two_phones(d.path(), &fake).await;
        let at = |id: &str, st| info(id, st, "claude-work", "Work");
        report(
            &state,
            vec![
                at("s0", SessionState::Working),
                at("s1", SessionState::Working),
            ],
        );
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        report(
            &state,
            vec![
                at("s0", SessionState::Blocked),
                at("s1", SessionState::Blocked),
            ],
        );
        fake.wait_for(4).await;
        // s0 is answered (back to work); s1 disappears.
        report(&state, vec![at("s0", SessionState::Working)]);
        fake.wait_for(6).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let new = to(&fake, "new-token");
        let clears: Vec<&Value> = new
            .iter()
            .filter(|m| m["data"]["event"] == "clear")
            .collect();
        let mut ids: Vec<&str> = clears
            .iter()
            .map(|m| m["data"]["session"].as_str().unwrap())
            .collect();
        ids.sort();
        assert_eq!(ids, ["s0", "s1"], "{new:?}");
        assert!(clears.iter().all(|m| m["android"]["priority"] == "normal"));
    }

    #[tokio::test]
    async fn clear_only_to_clears_devices() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = two_phones(d.path(), &fake).await;
        let at = |st| info("s0", st, "claude-work", "Work");
        report(&state, vec![at(SessionState::Working)]);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        report(&state, vec![at(SessionState::Blocked)]);
        fake.wait_for(2).await;
        report(&state, vec![at(SessionState::Working)]);
        fake.wait_for(3).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(
            to(&fake, "live-token").len(),
            1,
            "a legacy app gets no clear"
        );
        let new = to(&fake, "new-token");
        assert_eq!(new.len(), 2);
        assert_eq!(new[1]["data"], json!({"event": "clear", "session": "s0"}));
        // A clear is not a push: it does not count toward the device's cap.
        let sender = state.push.sender.as_ref().unwrap().lock().await;
        assert!(!sender.limiter.full("new-token", Instant::now()));
    }

    #[tokio::test]
    async fn becoming_active_clears_finished() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = two_phones(d.path(), &fake).await;
        let at = |st| info("s0", st, "claude-work", "Work");
        report(&state, vec![at(SessionState::Working)]);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        report(&state, vec![at(SessionState::Done)]);
        fake.wait_for(2).await;
        assert_eq!(to(&fake, "new-token")[0]["data"]["event"], "finished");
        // The owner comes to a view: the finishes go from the phone that takes clears.
        typing(&state);
        fake.wait_for(3).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let new = to(&fake, "new-token");
        assert_eq!(new.len(), 2, "{new:?}");
        assert_eq!(
            new[1]["data"],
            json!({"event": "clear", "scope": "finished"})
        );
        assert_eq!(to(&fake, "live-token").len(), 1);
    }

    #[test]
    fn every_current_message_names_its_category() {
        for event in [PushEvent::NeedsInput, PushEvent::Finished, PushEvent::Held] {
            let n = Notice::of(&transition(event, "fix-login"), true, 1);
            let key = Category::of(event).key();
            // iOS needs it to clear the finished; on Android it is one more data field.
            assert_eq!(n.message(&iphone("t"))["data"]["category"], key);
            assert_eq!(n.message(&current("t"))["data"]["category"], key);
            assert_eq!(n.message(&drawing("t"))["data"]["category"], key);
            // An app from before categories gets the message as before.
            assert!(n.message(&legacy("t"))["data"].get("category").is_none());
        }
    }

    #[test]
    fn a_held_wait_still_waits_by_its_kind() {
        let needs = Needs {
            input: ["waits"].into(),
            ..Needs::default()
        };
        let live: HashSet<&str> = ["waits", "answered", "done"].into();
        let of = |id: &str, event| Transition {
            session_id: id.into(),
            ..transition(event, "fix-login")
        };
        let open = |id: &str| id == "done" || id == "away";
        let still = |id, event| still_waits(&mut of(id, event), &needs, &live, open);
        assert_eq!(still("waits", PushEvent::NeedsInput), Still::Waits);
        assert_eq!(still("answered", PushEvent::NeedsInput), Still::Done);
        // Offline or missing: nobody knows yet.
        assert_eq!(still("away", PushEvent::NeedsInput), Still::Unknown);
        // A held item goes by its item, not by the session waiting (it may have finished).
        assert_eq!(still("done", PushEvent::Held), Still::Waits);
        assert_eq!(still("away", PushEvent::Held), Still::Waits);
        assert_eq!(still("waits", PushEvent::Held), Still::Done);
    }

    #[test]
    fn a_held_push_tells_of_the_flag_that_still_stands() {
        use PushEvent::{Held, NeedsInput};
        let needs = Needs {
            input: ["asks", "both"].into(),
            flags: [("both", PLUG), ("flag", PLUG), ("away", PLUG)].into(),
            ..Needs::default()
        };
        let live: HashSet<&str> = ["asks", "both", "flag", "none"].into();
        // The verdict on a held push of `event` that tells of flag `what`, and what it is then.
        let after = |id: &str, event, what: Option<&str>| {
            let mut t = Transition {
                session_id: id.into(),
                what: what.map(str::to_owned),
                ..transition(event, "fix-login")
            };
            let still = still_waits(&mut t, &needs, &live, |_| false);
            (still, t.event, t.what)
        };
        let plug = Some(PLUG.to_string());
        assert_eq!(
            after("flag", NeedsInput, Some(PLUG)),
            (Still::Waits, NeedsInput, plug.clone())
        );
        assert_eq!(
            after("both", NeedsInput, Some(PLUG)),
            (Still::Waits, NeedsInput, plug.clone())
        );
        // Settled, or another flag took its place (which had its own push).
        assert_eq!(after("none", NeedsInput, Some(PLUG)).0, Still::Done);
        assert_eq!(after("flag", NeedsInput, Some(KEY)).0, Still::Done);
        // Settled while the question stands: only the question is left.
        assert_eq!(
            after("asks", NeedsInput, Some(PLUG)),
            (Still::Waits, NeedsInput, None)
        );
        // It never told of the question, which had its own push or is the assistant's.
        let mut t = Transition {
            session_id: "asks".into(),
            what: Some(PLUG.into()),
            asks: false,
            ..transition(NeedsInput, "fix-login")
        };
        let still = still_waits(&mut t, &needs, &live, |_| false);
        assert_eq!(still, Still::Done);
        // The assistant's item is open, the flag that joined it settled.
        let mut t = Transition {
            session_id: "none".into(),
            what: Some(PLUG.into()),
            ..transition(Held, "fix-login")
        };
        let still = still_waits(&mut t, &needs, &live, |_| true);
        assert_eq!((still, t.event, &t.what), (Still::Waits, Held, &None));
        // So it is when the session was tagged automated since: its flag never notifies.
        let mut auto = info("none", SessionState::Working, "claude-work", "Work");
        auto.automated = Some(Default::default());
        auto.needs_you = Some(crate::fleet::proto::NeedsYou {
            what: PLUG.into(),
            ..Default::default()
        });
        let snap = snap_of(vec![auto]);
        t.what = Some(PLUG.into());
        let still = still_waits(&mut t, &Needs::of(&snap), &live, |_| true);
        assert_eq!((still, t.what), (Still::Waits, None));
        // Answered, and the flag that stands had its push before: nothing is left to tell.
        assert_eq!(after("flag", NeedsInput, None).0, Still::Done);
        // The assistant's item closed, the flag it came on top of still stands.
        assert_eq!(
            after("flag", Held, Some(PLUG)),
            (Still::Waits, NeedsInput, plug)
        );
        assert_eq!(after("flag", Held, None).0, Still::Done);
        // Its shell has ended: nothing to tell, unless it is started again.
        let over = Needs {
            input: ["both"].into(),
            flags: [("both", PLUG), ("flag", PLUG)].into(),
            ended: ["both", "flag"].into(),
            ..Needs::default()
        };
        for (id, asks, still) in [
            ("flag", false, Still::Unknown),
            ("flag", true, Still::Done),
            ("both", true, Still::Waits),
        ] {
            let mut t = Transition {
                session_id: id.into(),
                what: Some(PLUG.into()),
                asks,
                ..transition(NeedsInput, "fix-login")
            };
            assert_eq!(still_waits(&mut t, &over, &live, |_| false), still);
            assert_eq!(t.what.is_none(), asks, "{id}");
        }
        // Its machine is away: it goes once that is back.
        assert_eq!(after("away", NeedsInput, Some(PLUG)).0, Still::Unknown);
    }

    #[tokio::test]
    async fn a_held_item_notification_stays_while_the_item_is_open() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let dispatcher = &mut sender.dispatcher;
        let n = Notice::of(&transition(PushEvent::Held, "fix-login"), false, 1);
        assert_eq!(Shown::of(&n), Shown::Item);
        dispatcher
            .shown
            .insert(("t".into(), ID.into()), Shown::Item);
        // Live and not waiting (it finished): still shown while the item is open.
        let stale = |d: &Dispatcher, open: bool| {
            d.stale(|_| false, |_| true, |_| true, |_| open, |_| false)
        };
        assert!(stale(dispatcher, true).is_empty());
        assert_eq!(
            stale(dispatcher, false),
            [("t".to_string(), ID.to_string())]
        );
        // Gone: cleared whatever the item.
        assert_eq!(
            dispatcher
                .stale(|_| false, |_| false, |_| false, |_| true, |_| false)
                .len(),
            1
        );
    }

    #[tokio::test]
    async fn a_held_item_for_a_finished_session_is_not_cleared_while_open() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let clears = PushPrefs {
            draws: true,
            clears: true,
            ..PushPrefs::default()
        };
        let state = fleet_with(d.path(), &fake, true, Some(clears), |p| {
            p.idle_after = Duration::from_secs(2)
        });
        report(
            &state,
            vec![info("s1", SessionState::Done, "claude-work", "Work")],
        );
        let a = state.assistant.as_ref().unwrap();
        let id = a
            .store()
            .insert_item(&crate::fleet::server::assistant::store::tests::held(
                "s1", "fp",
            ))
            .unwrap();
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        held(&state, "s1", "fix-login").await;
        fake.wait_for(1).await;
        tokio::time::sleep(Duration::from_millis(1500)).await;
        assert_eq!(fake.events(), [("held".to_string(), "s1".to_string())]);
        // The item closes: now it goes from the phone.
        a.store()
            .resolve(
                id,
                crate::fleet::server::assistant::store::Resolution::Answered,
                1,
            )
            .unwrap();
        state.bump();
        fake.wait_for(2).await;
        assert_eq!(fake.events()[1], ("clear".to_string(), "s1".to_string()));
    }

    #[tokio::test]
    async fn a_held_item_of_a_finished_session_goes_at_idle() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |p| {
            p.idle_after = Duration::from_secs(2)
        });
        report(
            &state,
            vec![info("s1", SessionState::Done, "claude-work", "Work")],
        );
        state
            .assistant
            .as_ref()
            .unwrap()
            .store()
            .insert_item(&crate::fleet::server::assistant::store::tests::held(
                "s1", "fp",
            ))
            .unwrap();
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        typing(&state);
        held(&state, "s1", "fix-login").await;
        tokio::time::sleep(Duration::from_millis(500)).await;
        assert!(fake.messages().is_empty(), "held while active");
        fake.wait_for(1).await;
        assert_eq!(fake.events(), [("held".to_string(), "s1".to_string())]);
    }

    #[tokio::test]
    async fn a_clear_held_back_by_a_backoff_goes_later() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = two_phones(d.path(), &fake).await;
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let dispatcher = &mut sender.dispatcher;
        let key = |t: &str, id: &str| (t.to_string(), id.to_string());
        dispatcher
            .shown
            .insert(key("new-token", "s1"), Shown::Waiting);
        dispatcher.owe_finished(["new-token".to_string()]);
        let stale = |d: &Dispatcher| d.stale(|_| false, |_| true, |_| true, |_| true, |_| false);
        let gone = stale(dispatcher);
        assert_eq!(gone, [key("new-token", "s1")]);
        // Backing off: nothing goes, and nothing is forgotten.
        dispatcher.until = Some(Instant::now() + Duration::from_secs(3600));
        let t = send_clears(&state.auth, &gone, dispatcher).await;
        assert_eq!((t.sent, t.skipped), (0, 2));
        assert_eq!(stale(dispatcher), gone);
        assert!(dispatcher.owed_finished.contains("new-token"));
        // Later: both go, and are done with.
        dispatcher.until = None;
        let t = send_clears(&state.auth, &gone, dispatcher).await;
        assert_eq!(t.sent, 2);
        assert!(stale(dispatcher).is_empty());
        assert!(dispatcher.owed_finished.is_empty());
        assert_eq!(
            fake.events(),
            [key("clear", "s1"), key("clear", "")],
            "a session's clear, then the finished"
        );
        // A device that takes no clears: forgotten without a message.
        dispatcher
            .shown
            .insert(key("live-token", "s2"), Shown::Waiting);
        let gone = stale(dispatcher);
        let t = send_clears(&state.auth, &gone, dispatcher).await;
        assert_eq!(t, Tally::default());
        assert!(stale(dispatcher).is_empty());
    }

    #[tokio::test]
    async fn a_failing_clear_is_given_up_after_some_tries() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let dispatcher = &mut sender.dispatcher;
        dispatcher
            .shown
            .insert(("t".into(), "s1".into()), Shown::Waiting);
        dispatcher.owe_finished(["t".to_string()]);
        for _ in 1..CLEAR_TRIES {
            dispatcher.clear_failed("t", Some("s1"));
            dispatcher.clear_failed("t", None);
        }
        assert_eq!(dispatcher.shown.len(), 1, "retried");
        assert!(dispatcher.owed_finished.contains("t"));
        dispatcher.clear_failed("t", Some("s1"));
        dispatcher.clear_failed("t", None);
        assert!(dispatcher.shown.is_empty());
        assert!(dispatcher.owed_finished.is_empty());
        assert!(dispatcher.clear_failures.is_empty());
    }

    const PLUG: &str = "Plug in your iPhone";
    const KEY: &str = "Add the API key";

    /// A fleet with one phone that draws and takes clears, a 2 s cool-off, no `min_interval` and
    /// "s0" at work, its push loop past the baseline.
    async fn flag_fleet(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        assistant: bool,
    ) -> Arc<FleetState> {
        flag_fleet_every(dir, fake, assistant, Duration::ZERO).await
    }

    /// [`flag_fleet`] with `min_interval`.
    async fn flag_fleet_every(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        assistant: bool,
        min_interval: Duration,
    ) -> Arc<FleetState> {
        let prefs = PushPrefs {
            draws: true,
            clears: true,
            ..PushPrefs::default()
        };
        let state = fleet_with(dir, fake, assistant, Some(prefs), |p| {
            p.idle_after = Duration::from_secs(2);
            p.include_names = true;
            p.min_interval = min_interval;
        });
        s0(&state, SessionState::Working);
        state.start_push();
        tokio::time::sleep(Duration::from_millis(400)).await;
        state
    }

    fn s0(state: &FleetState, s: SessionState) {
        report(state, vec![info("s0", s, "claude-work", "Work")]);
    }

    /// Longer than the push loop takes to act on a change.
    async fn a_tick() {
        tokio::time::sleep(Duration::from_millis(1500)).await;
    }

    /// The body of each push so far; `clear` for a session's clear. Those of the finished, which
    /// go whenever the owner comes to a view, are left out.
    fn bodies(fake: &fake::FakeFcm) -> Vec<String> {
        fake.messages()
            .iter()
            .filter(|m| m["data"]["scope"] != "finished")
            .map(|m| m["data"]["body"].as_str().unwrap_or("clear").to_string())
            .collect()
    }

    /// Waits until there are `n` [`bodies`].
    async fn told(fake: &fake::FakeFcm, n: usize) {
        for _ in 0..1000 {
            if bodies(fake).len() >= n {
                return;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("expected {n}, got {:?}", bodies(fake));
    }

    /// Session `id` on `machine` asks "Which one?" in its text.
    fn asks_on(state: &FleetState, machine: &str, id: &str) {
        let asks = SessionInfo {
            needs: Some("Which one?".into()),
            ..info(id, SessionState::Blocked, "claude-work", "Work")
        };
        report_on(state, machine, asks);
    }

    /// `lead` on a machine of its own, with that question of session `id` on its board or not.
    fn lead_has(state: &FleetState, id: &str, has: bool) {
        use crate::fleet::proto::{Cover, SessionBoard};
        let cover = Cover {
            session: id.into(),
            needs: Some("Which one?".into()),
            ..Default::default()
        };
        let board = SessionBoard {
            live: true,
            covers: has.then_some(cover).into_iter().collect(),
            ..Default::default()
        };
        let lead = SessionInfo {
            board: Some(board),
            ..info("lead", SessionState::Working, "claude-work", "Work")
        };
        report_on(state, "mini-9", lead);
    }

    fn report_on(state: &FleetState, machine: &str, session: SessionInfo) {
        let r = MachineReport {
            machine: machine.into(),
            sessions: vec![session],
            ..MachineReport::default()
        };
        state.registry().report(machine, r, Instant::now());
        state.bump();
    }

    /// How often the phone was told of a question.
    fn asked(fake: &fake::FakeFcm) -> usize {
        let all = bodies(fake);
        all.iter().filter(|b| *b == "Which one?").count()
    }

    #[tokio::test]
    async fn a_question_there_at_a_restart_pushes_once_its_board_lets_go() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        asks_on(&state, "mini-2", "s2");
        a_tick().await;
        assert_eq!(asked(&fake), 0, "it may be old");
        lead_has(&state, "s2", true);
        a_tick().await;
        assert_eq!(asked(&fake), 0);
        lead_has(&state, "s2", false);
        told(&fake, 1).await;
        // They know now.
        lead_has(&state, "s2", true);
        a_tick().await;
        lead_has(&state, "s2", false);
        a_tick().await;
        assert_eq!(asked(&fake), 1);
    }

    /// Whether the push held is the question's own or the assistant's for its item.
    #[tokio::test]
    async fn a_push_held_at_a_view_is_not_lost_to_a_board() {
        for item in [false, true] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = flag_fleet(d.path(), &fake, false).await;
            typing(&state);
            asks_on(&state, "mini-1", "s0");
            tokio::time::sleep(Duration::from_millis(600)).await;
            if item {
                held(&state, "s0", "fix-login").await;
            }
            lead_has(&state, "s0", true);
            // They leave.
            tokio::time::sleep(Duration::from_millis(4000)).await;
            assert_eq!(asked(&fake), 0, "item: {item}");
            let sender = state.push.sender.as_ref().unwrap();
            assert!(sender.lock().await.held.is_empty(), "item: {item}");
            lead_has(&state, "s0", false);
            told(&fake, 1).await;
            a_tick().await;
            assert_eq!(asked(&fake), 1, "item: {item}");
        }
    }

    /// The board takes the question right when they leave, before the assistant closes its item.
    #[tokio::test]
    async fn an_open_item_for_a_question_on_a_board_does_not_push() {
        use crate::fleet::proto::With;
        use crate::fleet::server::assistant::store::{tests::held as item, Item};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |_| {});
        let store = state.assistant.as_ref().unwrap().store();
        let still = |needs: &str, covered: bool| {
            let mut s = info("s0", SessionState::Blocked, "claude-work", "Work");
            s.needs = Some(needs.into());
            s.with = covered.then(With::default);
            let snap = snap_of(vec![s]);
            let mut t = Transition {
                session_id: "s0".into(),
                ..transition(PushEvent::Held, "fix-login")
            };
            let open = |id: &str| open_item(&state, &snap, id);
            still_waits(&mut t, &Needs::of(&snap), &HashSet::from(["s0"]), open)
        };
        let (text, dialog) = ("Which one?", "answer: Which one? (A / B)");
        store.insert_item(&item("s0", "fp-1")).unwrap();
        for needs in [text, dialog] {
            assert_eq!(still(needs, false), Still::Waits);
            assert_eq!(still(needs, true), Still::Done);
        }
        // Another question, in its text beside the dialog.
        let beside = Item {
            in_text: true,
            ..item("s0", "fp-2")
        };
        store.insert_item(&beside).unwrap();
        assert_eq!(still(dialog, true), Still::Waits);
        assert_eq!(still(text, true), Still::Done);
    }

    #[tokio::test]
    async fn which_pushes_tell_of_a_question() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let dispatcher = &mut sender.dispatcher;
        let flag = |t: Transition, asks| Transition {
            what: Some(PLUG.into()),
            asks,
            ..t
        };
        let of = |event| transition(event, "fix-login");
        for (t, tells) in [
            (of(PushEvent::NeedsInput), true),
            (flag(of(PushEvent::NeedsInput), true), true),
            (of(PushEvent::Held), true),
            (of(PushEvent::Reminder), true),
            (flag(of(PushEvent::NeedsInput), false), false),
            (flag(of(PushEvent::Reminder), false), false),
            (of(PushEvent::Finished), false),
        ] {
            dispatcher.note(&t, "live-token", &Outcome::Failed("no".into()));
            assert!(dispatcher.told_questions.is_empty(), "it reached nobody");
            dispatcher.note(&t, "live-token", &Outcome::Sent);
            let told = !std::mem::take(&mut dispatcher.told_questions).is_empty();
            assert_eq!(told, tells, "{t:?}");
        }
    }

    #[tokio::test]
    async fn a_question_a_reminder_told_of_does_not_push_when_it_comes_back() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let at = |covered: bool| {
            let mut s = info("s0", SessionState::Blocked, "claude-work", "Work");
            s.needs = Some("Which one?".into());
            s.with = covered.then(crate::fleet::proto::With::default);
            snap_of(vec![s])
        };
        let mut detector = Detector::default();
        let mut reminders = Reminders::default();
        // There when the server started, so without a push of its own.
        let long_ago = Instant::now() - Duration::from_secs(3600);
        assert!(detector.next(&at(false), long_ago).is_empty());
        let waits = detector.waits().to_vec();
        let tally = remind_round(&state, &at(false), &waits, &mut reminders, &mut detector).await;
        assert_eq!(tally.sent, 1);
        assert!(detector.next(&at(true), Instant::now()).is_empty());
        assert!(detector.next(&at(false), Instant::now()).is_empty());
    }

    #[tokio::test]
    async fn an_item_for_a_question_on_a_board_pushes_nothing() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |_| {});
        asks_on(&state, "mini-1", "s0");
        lead_has(&state, "s0", true);
        held(&state, "s0", "fix-login").await;
        assert!(fake.messages().is_empty());
        lead_has(&state, "s0", false);
        held(&state, "s0", "fix-login").await;
        assert_eq!(fake.messages().len(), 1);
    }

    /// The board has its dialog; the assistant holds the question in its text beside that.
    #[tokio::test]
    async fn an_item_for_another_question_pushes_while_the_dialog_is_on_a_board() {
        use crate::fleet::proto::{Cover, SessionBoard};
        use crate::fleet::server::assistant::store::{tests::held as item, Item};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet(d.path(), &fake, true, |_| {});
        let at_dialog = SessionInfo {
            needs: Some("answer: Which one? (A / B)".into()),
            dialog: Some("d1".into()),
            ..info("s0", SessionState::Blocked, "claude-work", "Work")
        };
        report_on(&state, "mini-1", at_dialog);
        let cover = Cover {
            session: "s0".into(),
            dialog: Some("d1".into()),
            ..Default::default()
        };
        let board = SessionBoard {
            live: true,
            covers: vec![cover],
            ..Default::default()
        };
        let lead = SessionInfo {
            board: Some(board),
            ..info("lead", SessionState::Working, "claude-work", "Work")
        };
        report_on(&state, "mini-9", lead);
        let snap = state.snapshot();
        assert!(snap.sessions.iter().any(watch::covered));

        let store = state.assistant.as_ref().unwrap().store();
        store.insert_item(&item("s0", "fp-1")).unwrap();
        held(&state, "s0", "fix-login").await;
        assert!(fake.messages().is_empty(), "the board has that one");
        let in_text = Item {
            in_text: true,
            ..item("s0", "fp-2")
        };
        store.insert_item(&in_text).unwrap();
        held(&state, "s0", "fix-login").await;
        assert_eq!(fake.messages().len(), 1);
    }

    /// `s0` works, with this many questions open on its board.
    fn board_of(state: &FleetState, waiting: u32) {
        let board = crate::fleet::proto::SessionBoard {
            live: true,
            waiting,
            ..Default::default()
        };
        let s = SessionInfo {
            board: Some(board),
            ..info("s0", SessionState::Working, "claude-work", "Work")
        };
        report(state, vec![s]);
    }

    #[tokio::test]
    async fn a_boards_push_waits_for_the_owner_to_leave_and_goes_once_it_is_empty() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet_every(d.path(), &fake, false, Duration::ZERO).await;
        typing(&state);
        board_of(&state, 1);
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "the owner is at a view");
        told(&fake, 1).await;
        board_of(&state, 2);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs your input"]);
        board_of(&state, 0);
        told(&fake, 2).await;
        assert_eq!(bodies(&fake), ["Needs your input", "clear"]);
        board_of(&state, 1);
        told(&fake, 3).await;
        assert_eq!(bodies(&fake)[2], "Needs your input");
        // Answered while the owner is at a view: nothing goes.
        board_of(&state, 0);
        told(&fake, 4).await;
        typing(&state);
        board_of(&state, 1);
        a_tick().await;
        board_of(&state, 0);
        tokio::time::sleep(Duration::from_secs(3)).await;
        assert_eq!(bodies(&fake).len(), 4, "{:?}", bodies(&fake));
    }

    #[tokio::test]
    async fn a_board_away_for_a_moment_stays_on_the_phone() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet_every(d.path(), &fake, false, Duration::ZERO).await;
        board_of(&state, 1);
        told(&fake, 1).await;
        // Gone, then stale.
        s0(&state, SessionState::Working);
        a_tick().await;
        board_of(&state, 1);
        a_tick().await;
        let stale = crate::fleet::proto::SessionBoard {
            waiting: 1,
            ..Default::default()
        };
        let s = SessionInfo {
            board: Some(stale),
            ..info("s0", SessionState::Working, "claude-work", "Work")
        };
        report(&state, vec![s]);
        a_tick().await;
        board_of(&state, 1);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs your input"]);
    }

    /// The minutes of `s0`'s pushes, and of its reminders (one every 30 minutes, to one phone),
    /// with a look a minute. `at`: what it is at then (`needs` if blocked), and its board (live,
    /// open, version).
    fn told_over(
        minutes: u32,
        at: impl Fn(u32) -> (Option<&'static str>, (bool, u32, &'static str)),
    ) -> (Vec<u32>, Vec<u32>) {
        let t0 = Instant::now();
        let device = PushToken {
            token: "t".into(),
            name: "phone".into(),
            platform: crate::fleet::server::auth::Platform::Android,
            prefs: Some(PushPrefs {
                reminder_minutes: 30,
                ..PushPrefs::default()
            }),
        };
        let (mut detector, mut reminders) = (Detector::default(), Reminders::default());
        let (mut pushed, mut reminded) = (Vec::new(), Vec::new());
        for minute in 0..=minutes {
            let now = t0 + Duration::from_secs(60 * u64::from(minute));
            let (needs, (live, waiting, version)) = at(minute);
            let state = needs.map_or(SessionState::Working, |_| SessionState::Blocked);
            let mut s = info("s0", state, "claude-work", "Work");
            s.needs = needs.map(str::to_owned);
            s.board = Some(crate::fleet::proto::SessionBoard {
                live,
                waiting,
                version: version.into(),
                ..Default::default()
            });
            for t in detector.next(&snap_of(vec![s]), now) {
                assert!(t.asks);
                detector.told_question("s0");
                pushed.push(minute);
            }
            let waits: Vec<Wait> = detector.waits().iter().map(|(w, _)| w.clone()).collect();
            for due in reminders.due(now, &waits, std::slice::from_ref(&device)) {
                reminders.sent(&due);
                detector.reminded(&due.session_id);
                reminded.push(minute);
            }
        }
        (pushed, reminded)
    }

    #[test]
    fn a_board_that_keeps_growing_is_reminded_of() {
        // A question every 10 minutes for 4 hours.
        let (pushed, reminded) = told_over(240, |m| (None, (true, m / 10, "v")));
        assert_eq!(pushed, [10]);
        assert_eq!(reminded, [40, 80, 120, 160, 200, 240]);
    }

    /// The owner was told, and nothing changes but that the board comes and goes.
    #[test]
    fn a_guess_beside_a_board_that_comes_and_goes_is_reminded_of_as_one_wait() {
        const GUESS: &str = "answer the question in that session";
        let every_other_minute: fn(u32) -> bool = |m| m % 2 == 0;
        let naps: fn(u32) -> bool = |m| m % 60 < 40;
        for (hours, live) in [(8, every_other_minute), (12, naps)] {
            let told = told_over(60 * hours, |m| match m {
                0 => (None, (true, 0, "v0")),
                1 => (None, (true, 1, "v1")),
                m => (Some(GUESS), (live(m), 1, "v1")),
            });
            assert_eq!(told, (vec![1], vec![31, 61, 91]), "{hours}");
        }
    }

    #[test]
    fn a_question_in_place_of_another_brings_new_reminders_and_no_push() {
        let told = told_over(400, |m| {
            let version = if m < 100 { "a" } else { "b" };
            (None, (true, m.min(1), version))
        });
        assert_eq!(told, (vec![1], vec![31, 61, 91, 130, 160, 190]));
    }

    /// Its board's next reminder does not come right after the owner answered it.
    #[test]
    fn an_answer_to_its_own_question_starts_its_boards_reminders_over() {
        let told = told_over(150, |m| {
            let asks = (40..50).contains(&m).then_some("answer: A? (A / B)");
            (asks, (true, m.min(1), "v"))
        });
        assert_eq!(told, (vec![1, 40], vec![31, 80, 110, 140]));
    }

    #[tokio::test]
    async fn a_reminder_that_went_out_lets_more_questions_bring_new_ones() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let at = |waiting| {
            let mut s = info("s0", SessionState::Working, "claude-work", "Work");
            s.board = Some(crate::fleet::proto::SessionBoard {
                live: true,
                waiting,
                ..Default::default()
            });
            snap_of(vec![s])
        };
        let (mut detector, mut reminders) = (Detector::default(), Reminders::default());
        let long_ago = Instant::now() - Duration::from_secs(3600);
        detector.next(&at(0), long_ago);
        assert_eq!(detector.next(&at(1), long_ago).len(), 1);
        let waits = detector.waits().to_vec();
        let tally = remind_round(&state, &at(1), &waits, &mut reminders, &mut detector).await;
        assert_eq!(tally.sent, 1);
        let now = Instant::now();
        assert!(detector.next(&at(2), now).is_empty());
        assert_eq!(detector.waits()[0].0.since, now);
    }

    /// What the phone shows of a flag and a board by one push stays while either stands.
    #[tokio::test]
    async fn a_flag_that_shared_its_boards_push_leaves_it_there_when_settled() {
        for flag_first in [true, false] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = flag_fleet_every(d.path(), &fake, false, Duration::ZERO).await;
            let raise = || state.raise_flag("s0", PLUG, false).unwrap();
            if flag_first {
                raise();
            } else {
                board_of(&state, 1);
            }
            told(&fake, 1).await;
            a_tick().await;
            if flag_first {
                board_of(&state, 1);
            } else {
                raise();
            }
            a_tick().await;
            state.settle_flag("s0").unwrap();
            a_tick().await;
            assert_eq!(bodies(&fake).len(), 1, "{:?}", bodies(&fake));
            board_of(&state, 0);
            told(&fake, 2).await;
            assert_eq!(bodies(&fake)[1], "clear");
        }
    }

    #[tokio::test]
    async fn a_flag_raised_while_its_board_waits_is_told_of_by_that_push() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet_every(d.path(), &fake, false, Duration::ZERO).await;
        board_of(&state, 1);
        told(&fake, 1).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        // The other way round.
        board_of(&state, 0);
        a_tick().await;
        board_of(&state, 1);
        a_tick().await;
        let all = bodies(&fake);
        assert_eq!(all.iter().filter(|b| *b != "clear").count(), 1, "{all:?}");
    }

    #[tokio::test]
    async fn a_flag_and_a_question_do_not_share_the_interval() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let minute = Duration::from_secs(60);
        let state = flag_fleet_every(d.path(), &fake, false, minute).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        assert_eq!(
            fake.events(),
            [("needs_input".to_string(), "s0".to_string())]
        );
        s0(&state, SessionState::Blocked);
        told(&fake, 2).await;
        a_tick().await;
        assert_eq!(
            bodies(&fake),
            ["Needs you: Plug in your iPhone", "Needs your input"]
        );
    }

    #[tokio::test]
    async fn a_reworded_flag_waits_out_the_interval_and_goes_once() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let every = Duration::from_secs(5);
        let state = flag_fleet_every(d.path(), &fake, false, every).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        let first = Instant::now();
        for what in ["Plug the iPhone in", "Connect your iPhone", KEY] {
            state.raise_flag("s0", what, false).unwrap();
            tokio::time::sleep(Duration::from_millis(1100)).await;
        }
        assert_eq!(bodies(&fake).len(), 1, "{:?}", bodies(&fake));
        told(&fake, 2).await;
        assert!(first.elapsed() > every - Duration::from_millis(500));
        let second = [
            "Needs you: Plug in your iPhone",
            "Needs you: Add the API key",
        ];
        assert_eq!(bodies(&fake), second);
        // Settled before the interval is over: nothing goes but the clear.
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        state.settle_flag("s0").unwrap();
        tokio::time::sleep(every).await;
        assert_eq!(bodies(&fake)[2..], ["clear"]);
    }

    /// The assistant claims the question "s0" is about to ask.
    fn claim_s0(state: &FleetState) {
        state.assistant.as_ref().unwrap().sync_push_claims(
            &[("s0".to_string(), "k".to_string())].into(),
            &["s0".to_string()].into(),
            now_ms(),
        );
    }

    #[tokio::test]
    async fn a_flag_goes_while_the_assistant_handles_the_question() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        claim_s0(&state);
        s0(&state, SessionState::Blocked);
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "claimed: {:?}", bodies(&fake));
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        // The assistant sees to the question: the flag was told, once.
        assert!(state.assistant.as_ref().unwrap().note_held("s0"));
        s0(&state, SessionState::Working);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_claimed_question_let_go_still_follows_the_flag() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        claim_s0(&state);
        s0(&state, SessionState::Blocked);
        a_tick().await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        let a = state.assistant.as_ref().unwrap();
        a.release_push_claim("s0", "k");
        told(&fake, 2).await;
        // The owner was told of the wait now: another flag gets no push of its own.
        state.raise_flag("s0", KEY, false).unwrap();
        a_tick().await;
        assert_eq!(
            bodies(&fake),
            ["Needs you: Plug in your iPhone", "Needs your input"]
        );
    }

    #[tokio::test]
    async fn a_flag_skipped_for_a_question_goes_if_that_push_never_went() {
        // The assistant dropped the question's push; the session still waits.
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        claim_s0(&state);
        s0(&state, SessionState::Blocked);
        a_tick().await;
        assert!(state.assistant.as_ref().unwrap().note_held("s0"));
        a_tick().await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        s0(&state, SessionState::Working);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);

        // The question's push was lost to the phone's cap.
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let fill = || async {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            while sender.limiter.allow_catch_up("live-token", Instant::now()) {}
        };
        fill().await;
        s0(&state, SessionState::Blocked);
        a_tick().await;
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        s0(&state, SessionState::Working);
        a_tick().await;
        assert!(bodies(&fake).is_empty());
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        sender.limiter.forget("live-token");
        drop(sender);
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_flag_past_the_cap_goes_later() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let full = |state: &Arc<FleetState>| {
            let state = state.clone();
            async move {
                let mut sender = state.push.sender.as_ref().unwrap().lock().await;
                while sender.limiter.allow_catch_up("live-token", Instant::now()) {}
            }
        };
        full(&state).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        assert!(fake.messages().is_empty());
        state
            .push
            .sender
            .as_ref()
            .unwrap()
            .lock()
            .await
            .limiter
            .forget("live-token");
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_question_does_not_wait_out_a_flag_s_retry() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let waits = async || {
            let sender = state.push.sender.as_ref().unwrap().lock().await;
            (sender.limiter).retry_waits("live-token", "s0", Instant::now())
        };
        fake.refuse(&["live-token"]);
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        assert!(waits().await, "refused: tried again in a minute");
        fake.refuse(&[]);
        typing(&state);
        s0(&state, SessionState::Blocked);
        told(&fake, 1).await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_question_that_keeps_failing_is_not_tried_every_tick() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        fake.refuse(&["live-token"]);
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        typing(&state);
        s0(&state, SessionState::Blocked);
        // Past the cool-off, and tried.
        tokio::time::sleep(Duration::from_millis(4500)).await;
        fake.refuse(&[]);
        a_tick().await;
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "{:?}", bodies(&fake));
    }

    #[tokio::test]
    async fn a_move_push_ends_the_wait_of_a_refused_flag() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        let mut r = Reminders::default();
        let now = Instant::now();
        fake.refuse(&["live-token"]);
        assert_eq!(look(&state, &mut r, now).await.failed, 1);
        fake.refuse(&[]);
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            let Sender {
                limiter,
                dispatcher,
                ..
            } = &mut *sender;
            let moved = Notice::test();
            let t = send_move(&state.auth, &moved, limiter, dispatcher).await;
            assert_eq!(t.sent, 2);
        }
        assert_eq!(look(&state, &mut r, now).await.sent, 1);
    }

    #[tokio::test]
    async fn a_finish_held_for_another_device_does_not_replace_the_news_later() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        let prefs = Some(PushPrefs::default());
        add_device(&state, "other", Platform::Android, prefs);
        let key = ("live-token".to_string(), "s0".to_string());
        let now = Instant::now();
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            sender.dispatcher.news.insert(key.clone(), (now, now));
            while sender.limiter.allow_catch_up("other", now) {}
        }
        let finish = async |now: Instant| {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            let Sender {
                limiter,
                dispatcher,
                held,
            } = &mut *sender;
            let due = held.release(now, |_| Still::Waits, |_| true, |_| false);
            let c = CatchUp {
                held,
                reminders: &mut Reminders::default(),
                limiter,
                dispatcher,
            };
            let sounded = &mut HashSet::new();
            catch_up(&state.auth, &state.push.cfg, &due, c, 1, now, sounded).await
        };
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            let t = Transition {
                session_id: "s0".into(),
                ..transition(PushEvent::Finished, "fix-login")
            };
            assert!(sender.held.hold(t, now).is_none());
        }
        assert_eq!(finish(now).await.sent, 0);
        // The news is no longer recent, and the other device has room again.
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            sender.dispatcher.news.remove(&key);
        }
        assert_eq!(finish(now + watch::GLOBAL_WINDOW).await.sent, 1);
        assert!(to(&fake, "live-token").is_empty());
        assert_eq!(to(&fake, "other").len(), 1);
    }

    #[tokio::test]
    async fn a_flag_raised_at_a_view_goes_after_idle_after() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "held: {:?}", bodies(&fake));
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
        // Settled while still at the view: nothing goes.
        state.settle_flag("s0").unwrap();
        told(&fake, 2).await;
        typing(&state);
        state.raise_flag("s0", KEY, false).unwrap();
        tokio::time::sleep(Duration::from_millis(700)).await;
        state.settle_flag("s0").unwrap();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(bodies(&fake).len(), 2, "{:?}", bodies(&fake));
    }

    #[tokio::test]
    async fn a_flag_outlives_a_question_answered_at_the_view() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        s0(&state, SessionState::Blocked);
        tokio::time::sleep(Duration::from_millis(600)).await;
        // The question's push is held, so nobody was told of the wait this flag joins.
        state.raise_flag("s0", PLUG, false).unwrap();
        tokio::time::sleep(Duration::from_millis(600)).await;
        s0(&state, SessionState::Working);
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
        // Told now. Another question, answered at the view, does not repeat it.
        typing(&state);
        s0(&state, SessionState::Blocked);
        tokio::time::sleep(Duration::from_millis(600)).await;
        s0(&state, SessionState::Working);
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert_eq!(bodies(&fake).len(), 1, "{:?}", bodies(&fake));
    }

    /// "s0" at work, one of its shells waiting for the owner.
    fn s0_shell(state: &FleetState) {
        let mut s = info("s0", SessionState::Working, "claude-work", "Work");
        s.shell_waits = vec![crate::fleet::proto::ShellWait {
            shell_id: "b1".into(),
            what: "Review the mock".into(),
            ..Default::default()
        }];
        report(state, vec![s]);
    }

    /// Long enough for the push loop to look, too short for the cool-off to end.
    async fn a_look() {
        tokio::time::sleep(Duration::from_millis(500)).await;
    }

    #[tokio::test]
    async fn a_shell_s_flag_nobody_was_told_of_goes_once_the_agent_s_is_settled() {
        const MOCK: &str = "Needs you: Review the mock";
        // The agent's flags come and go while the shell's is held behind them.
        for agent in [vec![PLUG], vec![PLUG, KEY]] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = flag_fleet(d.path(), &fake, false).await;
            typing(&state);
            s0_shell(&state);
            a_look().await;
            for what in &agent {
                state.raise_flag("s0", what, false).unwrap();
                a_look().await;
            }
            state.settle_flag("s0").unwrap();
            may_go(&state);
            told(&fake, 1).await;
            a_tick().await;
            assert_eq!(bodies(&fake), [MOCK], "{agent:?}");
        }
        // The agent's goes first, with the shell's behind it.
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        s0_shell(&state);
        a_look().await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        state.settle_flag("s0").unwrap();
        may_go(&state);
        told(&fake, 2).await;
        // Told of both now: the shell's showing again is no news.
        state.raise_flag("s0", KEY, false).unwrap();
        told(&fake, 3).await;
        state.settle_flag("s0").unwrap();
        may_go(&state);
        a_tick().await;
        assert_eq!(
            bodies(&fake),
            [
                "Needs you: Plug in your iPhone",
                MOCK,
                "Needs you: Add the API key"
            ]
        );
    }

    /// The time the flag of "s0"'s shell must wait for is over.
    fn may_go(state: &FleetState) {
        let mut reg = state.registry();
        reg.delay_shells("s0", &["b1".into()], Instant::now());
        drop(reg);
        state.bump();
    }

    /// "s0" in `state`, its shell `b1` waiting for the phone in words of its own.
    fn s0_poll(state: &FleetState, s: SessionState, ended: bool) {
        let mut s = info("s0", s, "claude-work", "Work");
        s.shell_waits = vec![crate::fleet::proto::ShellWait {
            shell_id: "b1".into(),
            what: "Connect the phone by cable".into(),
            ended,
            ..Default::default()
        }];
        report(state, vec![s]);
    }

    /// The agent's flag [`PLUG`] of "s0" was pushed and goes, `b1` running behind it unless it was
    /// `over`. What was pushed since, but for clears.
    async fn uncovered(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        dismissed: bool,
        over: bool,
    ) -> Arc<FleetState> {
        let state = flag_fleet(dir, fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(fake, 1).await;
        s0_poll(&state, SessionState::Working, over);
        a_look().await;
        match dismissed {
            true => state.dismiss_flag("s0", None).unwrap(),
            false => state.settle_flag("s0").unwrap(),
        }
        let listed = state.snapshot().sessions[0].info.needs_you.is_some();
        assert_eq!(listed, !over);
        a_tick().await;
        state
    }

    fn pushes(fake: &fake::FakeFcm) -> Vec<String> {
        let mut sent = bodies(fake);
        sent.retain(|b| b != "clear");
        sent
    }

    #[tokio::test]
    async fn one_wait_in_two_wordings_pushes_once() {
        const FIRST: &str = "Needs you: Plug in your iPhone";
        let case = async |dismissed: bool, over: bool| {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = uncovered(d.path(), &fake, dismissed, over).await;
            if dismissed && over {
                // Started again, it is still the wait the owner dismissed.
                s0_poll(&state, SessionState::Working, false);
                may_go(&state);
                a_tick().await;
                assert_eq!(pushes(&fake), [FIRST]);
                return;
            }
            // The poll sees the phone a moment later.
            assert_eq!(pushes(&fake), [FIRST], "{dismissed}");
            s0_poll(&state, SessionState::Working, true);
            may_go(&state);
            a_tick().await;
            assert_eq!(pushes(&fake), [FIRST], "{dismissed}");
            s0_poll(&state, SessionState::Done, true);
            a_tick().await;
            assert_eq!(pushes(&fake), [FIRST, "Finished"], "{dismissed}");
        };
        tokio::join!(
            case(false, true),
            case(false, false),
            case(true, true),
            case(true, false)
        );
    }

    #[tokio::test]
    async fn another_wait_behind_a_flag_that_goes_is_pushed_after_a_while() {
        let case = async |dismissed: bool, over: bool| {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = uncovered(d.path(), &fake, dismissed, over).await;
            if over {
                // It ended just as the agent settled its flag, whose turn starts it again.
                s0_poll(&state, SessionState::Working, false);
                assert!(state.snapshot().sessions[0].info.needs_you.is_some());
                a_tick().await;
            }
            // The notification of the flag that went goes meanwhile.
            let first = ["Needs you: Plug in your iPhone", "clear"];
            assert_eq!(bodies(&fake), first, "{dismissed} {over}: not yet");
            may_go(&state);
            a_tick().await;
            assert_eq!(
                bodies(&fake)[2..],
                ["Needs you: Connect the phone by cable"],
                "{dismissed} {over}"
            );
        };
        tokio::join!(case(false, false), case(true, false), case(false, true));
    }

    /// "s0" at work, its shell `b1` waiting in the very words of the agent's flag [`PLUG`].
    fn s0_same_words(state: &FleetState) {
        let mut s = info("s0", SessionState::Working, "claude-work", "Work");
        s.shell_waits = vec![crate::fleet::proto::ShellWait {
            shell_id: "b1".into(),
            what: PLUG.into(),
            ..Default::default()
        }];
        report(state, vec![s]);
    }

    #[tokio::test]
    async fn a_held_flag_settled_before_a_shell_s_in_the_same_words_is_pushed_and_stays() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        state.raise_flag("s0", PLUG, false).unwrap();
        s0_same_words(&state);
        a_look().await;
        state.settle_flag("s0").unwrap();
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_told_flag_settled_before_a_shell_s_in_the_same_words_stays_on_the_phone() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        s0_same_words(&state);
        a_look().await;
        state.settle_flag("s0").unwrap();
        a_tick().await;
        may_go(&state);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn a_dismissed_flag_takes_a_shell_s_in_the_same_words_along() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        s0_same_words(&state);
        a_look().await;
        state.dismiss_flag("s0", None).unwrap();
        assert_eq!(state.snapshot().sessions[0].info.needs_you, None);
        a_tick().await;
        may_go(&state);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone", "clear"]);
    }

    #[tokio::test]
    async fn a_question_meanwhile_does_not_swallow_a_wait_that_is_told_of_later() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = uncovered(d.path(), &fake, false, false).await;
        s0_poll(&state, SessionState::Blocked, false);
        a_tick().await;
        may_go(&state);
        a_tick().await;
        assert_eq!(
            pushes(&fake),
            [
                "Needs you: Plug in your iPhone",
                "Needs your input",
                "Needs you: Connect the phone by cable"
            ]
        );
    }

    #[tokio::test]
    async fn a_poll_started_over_pushes_once_and_its_end_lets_the_finish_go() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        for ended in [false, true, false, true, false] {
            s0_poll(&state, SessionState::Working, ended);
            a_look().await;
        }
        let first = ["Needs you: Connect the phone by cable"];
        assert_eq!(bodies(&fake), first);
        s0_poll(&state, SessionState::Done, true);
        told(&fake, 2).await;
        assert_eq!(bodies(&fake), [first[0], "Finished"]);
        // The flag goes: the finish stays on the phone.
        s0(&state, SessionState::Done);
        a_tick().await;
        assert_eq!(bodies(&fake).len(), 2);
    }

    #[tokio::test]
    async fn a_flag_held_at_a_restart_goes_after_it_and_a_told_one_does_not() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let start = async |known: bool| {
            let db = d.path().join("fleet.db");
            let auth = FleetAuth::open(&db).unwrap();
            if !known {
                fake::register_phone_with(&auth, Some(&PushPrefs::default()));
            }
            let mut push = fake.cfg(d.path());
            push.idle_after = Duration::from_secs(60);
            push.include_names = true;
            let settings = Settings {
                push,
                fleet_db: Some(db),
                ..Settings::default()
            };
            let state = FleetState::new(auth, settings);
            if known {
                state.start_push();
                a_look().await;
            }
            s0(&state, SessionState::Working);
            if !known {
                state.start_push();
                a_look().await;
            }
            state
        };
        let state = start(false).await;
        typing(&state);
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "held");
        drop(state);
        for _ in 0..2 {
            let state = start(true).await;
            told(&fake, 1).await;
            a_tick().await;
            drop(state);
        }
        assert_eq!(bodies(&fake).len(), 1, "{:?}", bodies(&fake));
    }

    #[tokio::test]
    async fn a_settled_flag_s_held_push_is_not_a_question_s() {
        // Held at a view; the question that came after is the assistant's.
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        typing(&state);
        state.raise_flag("s0", PLUG, false).unwrap();
        a_look().await;
        claim_s0(&state);
        s0(&state, SessionState::Blocked);
        a_look().await;
        state.settle_flag("s0").unwrap();
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert!(bodies(&fake).is_empty(), "{:?}", bodies(&fake));

        // Held for the interval; the question that came after had its own push.
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let every = Duration::from_secs(4);
        let state = flag_fleet_every(d.path(), &fake, false, every).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        state.raise_flag("s0", KEY, false).unwrap();
        a_look().await;
        s0(&state, SessionState::Blocked);
        told(&fake, 2).await;
        state.settle_flag("s0").unwrap();
        tokio::time::sleep(every + Duration::from_secs(1)).await;
        assert_eq!(
            bodies(&fake),
            ["Needs you: Plug in your iPhone", "Needs your input"]
        );
    }

    #[tokio::test]
    async fn a_settled_flag_leaves_the_notification_of_a_question_that_stands() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let every = Duration::from_secs(3);
        let state = flag_fleet_every(d.path(), &fake, false, every).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        state.raise_flag("s0", KEY, false).unwrap();
        a_look().await;
        s0(&state, SessionState::Blocked);
        told(&fake, 2).await;
        // The flag that waited for the interval goes last, in the question's place.
        told(&fake, 3).await;
        state.settle_flag("s0").unwrap();
        a_tick().await;
        let so_far = [
            "Needs you: Plug in your iPhone",
            "Needs your input",
            "Needs you: Add the API key",
        ];
        assert_eq!(bodies(&fake), so_far, "the question still stands");
        s0(&state, SessionState::Working);
        told(&fake, 4).await;
        assert_eq!(bodies(&fake)[3], "clear");
    }

    /// Two phones, `live-token` and `other`, with the flag [`PLUG`] of "s0" held for them.
    async fn flag_for_two(
        dir: &std::path::Path,
        fake: &fake::FakeFcm,
        min_interval: Duration,
    ) -> Arc<FleetState> {
        let state = fleet_with(dir, fake, false, Some(PushPrefs::default()), |p| {
            p.min_interval = min_interval
        });
        add_device(
            &state,
            "other",
            Platform::Android,
            Some(PushPrefs::default()),
        );
        let flag = Transition {
            what: Some(PLUG.into()),
            asks: false,
            ..needs("s0")
        };
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        assert!(sender.held.hold(flag, Instant::now()).is_none());
        drop(sender);
        state
    }

    /// One look at the held pushes at `now`, all of which still stand.
    async fn look(state: &FleetState, reminders: &mut Reminders, now: Instant) -> Tally {
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let Sender {
            limiter,
            dispatcher,
            held,
        } = &mut *sender;
        let due = held.release(now, |_| Still::Waits, |_| false, |_| false);
        let c = CatchUp {
            held,
            reminders,
            limiter,
            dispatcher,
        };
        let sounded = &mut HashSet::new();
        catch_up(&state.auth, &state.push.cfg, &due, c, 1, now, sounded).await
    }

    /// The reminders due now of the flag, which has blocked "s0" for 20 minutes.
    async fn remind_of_flag(state: &FleetState, reminders: &mut Reminders) -> Tally {
        let since = Instant::now() - Duration::from_secs(20 * 60);
        remind_of(state, reminders, since, Some(PLUG)).await
    }

    /// The reminders due now of what "s0" waits for since `since`: a flag, or its question.
    async fn remind_of(
        state: &FleetState,
        reminders: &mut Reminders,
        since: Instant,
        what: Option<&str>,
    ) -> Tally {
        let wait = Wait {
            session_id: "s0".into(),
            since,
            baseline: false,
            paused: false,
        };
        let t = Transition {
            what: what.map(str::to_owned),
            event: PushEvent::Reminder,
            asks: false,
            ..needs("s0")
        };
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let Sender {
            limiter,
            dispatcher,
            held,
        } = &mut *sender;
        let c = CatchUp {
            held,
            reminders,
            limiter,
            dispatcher,
        };
        remind(&state.auth, &state.push.cfg, &[(wait, t)], c, 1).await
    }

    #[tokio::test]
    async fn a_flag_a_device_failed_to_get_is_tried_again() {
        // `min_interval`, and the seconds between tries that makes: a minute at least.
        for (every, wait) in [(0, 60), (90, 90)] {
            let fake = fake::fake_fcm().await;
            let d = tempfile::tempdir().unwrap();
            let state = flag_for_two(d.path(), &fake, Duration::from_secs(every)).await;
            let mut r = Reminders::default();
            let t0 = Instant::now();
            let at = |s| t0 + Duration::from_secs(s);
            fake.refuse(&["live-token"]);
            let t = look(&state, &mut r, t0).await;
            assert_eq!((t.sent, t.failed), (1, 1));
            assert_eq!(look(&state, &mut r, at(1)).await, Tally::default());
            assert_eq!(look(&state, &mut r, at(wait - 1)).await, Tally::default());
            let t = look(&state, &mut r, at(wait)).await;
            assert_eq!((t.sent, t.failed), (0, 1), "still refused");
            // The wait doubles.
            fake.refuse(&[]);
            assert_eq!(
                look(&state, &mut r, at(3 * wait - 1)).await,
                Tally::default()
            );
            assert_eq!(look(&state, &mut r, at(3 * wait)).await.sent, 1);
            assert_eq!(look(&state, &mut r, at(9 * wait)).await, Tally::default());
            assert_eq!(to(&fake, "live-token").len(), 1);
            assert_eq!(to(&fake, "other").len(), 1);
        }
    }

    #[tokio::test]
    async fn a_flag_a_reminder_told_of_is_not_tried_again() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        let now = Instant::now();
        fake.refuse(&["live-token", "other"]);
        assert_eq!(look(&state, &mut Reminders::default(), now).await.failed, 2);
        // The reminder reaches one of them.
        fake.refuse(&["other"]);
        let mut r = Reminders::default();
        let t = remind_of_flag(&state, &mut r).await;
        assert_eq!((t.sent, t.failed), (1, 1));
        fake.refuse(&[]);
        let later = now + Duration::from_secs(60);
        assert_eq!(look(&state, &mut r, later).await.sent, 1);
        assert_eq!(to(&fake, "live-token").len(), 1);
        assert_eq!(to(&fake, "other").len(), 1);
    }

    #[tokio::test]
    async fn a_push_after_a_reminder_does_not_restart_the_count() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        let both = Transition {
            what: Some(PLUG.into()),
            ..needs("s0")
        };
        let hold = async |t| {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            assert!(sender.held.hold(t, Instant::now()).is_none());
        };
        hold(both).await;
        let mut r = Reminders::default();
        let now = Instant::now();
        let since = now - Duration::from_secs(20 * 60);
        fake.refuse(&["live-token", "other"]);
        assert_eq!(look(&state, &mut r, now).await.failed, 2);
        // The question's first reminder reaches one of them; the flag is still to be told.
        fake.refuse(&["other"]);
        let t = remind_of(&state, &mut r, since, None).await;
        assert_eq!((t.sent, t.failed), (1, 1));
        fake.refuse(&[]);
        let later = now + Duration::from_secs(60);
        assert_eq!(look(&state, &mut r, later).await.sent, 2);
        let devices = state.auth.push_tokens(None).unwrap();
        let wait = Wait {
            session_id: "s0".into(),
            since,
            baseline: false,
            paused: false,
        };
        let mut more = Vec::new();
        for m in 0..=180 {
            let at = later + Duration::from_secs(60 * m);
            for due in r.due(at, std::slice::from_ref(&wait), &devices) {
                r.sent(&due);
                more.push(due.token);
            }
        }
        let of = |token: &str| more.iter().filter(|t| *t == token).count();
        assert_eq!(of("live-token"), 2, "three in all");
        assert_eq!(of("other"), 3, "told only now: its own count");
    }

    #[tokio::test]
    async fn no_reminder_right_after_a_flag_that_reached_one_device_only() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        fake.refuse(&["other"]);
        let mut r = Reminders::default();
        let t = look(&state, &mut r, Instant::now()).await;
        assert_eq!((t.sent, t.failed), (1, 1));
        assert_eq!(remind_of_flag(&state, &mut r).await.sent, 0);
        assert_eq!(to(&fake, "live-token").len(), 1);
    }

    #[tokio::test]
    async fn a_refused_device_is_tried_less_and_less_often() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        fake.refuse(&["live-token"]);
        let mut r = Reminders::default();
        let t0 = Instant::now();
        let mut tries = Vec::new();
        for s in (0..=3600).step_by(10) {
            let now = t0 + Duration::from_secs(s);
            if look(&state, &mut r, now).await.failed > 0 {
                tries.push(s / 60);
            }
        }
        assert_eq!(tries, [0, 1, 3, 7, 15, 30, 45, 60]);
        // Another flag of the session is no reason to start over; a push that gets there is.
        let flag = |what: &str| Transition {
            what: Some(what.into()),
            asks: false,
            ..needs("s0")
        };
        let hold = async |what| {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            sender.held.hold(flag(what), t0);
        };
        let at = |m: u64| t0 + Duration::from_secs(60 * m);
        hold(KEY).await;
        assert_eq!(look(&state, &mut r, at(61)).await.failed, 0);
        fake.refuse(&[]);
        assert_eq!(look(&state, &mut r, at(75)).await.sent, 1);
        fake.refuse(&["live-token"]);
        hold(PLUG).await;
        assert_eq!(look(&state, &mut r, at(80)).await.failed, 1);
        assert_eq!(look(&state, &mut r, at(81)).await.failed, 1);
    }

    #[tokio::test]
    async fn failed_pushes_leave_room_for_a_question() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        let many = 2 * watch::GLOBAL_CAP;
        {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            for i in 0..many {
                let flag = Transition {
                    what: Some(PLUG.into()),
                    asks: false,
                    ..needs(&format!("s{i}"))
                };
                sender.held.hold(flag, Instant::now());
            }
        }
        let ask = async |ids: Vec<String>| {
            let mut sender = state.push.sender.as_ref().unwrap().lock().await;
            let Sender {
                limiter,
                dispatcher,
                ..
            } = &mut *sender;
            let all: Vec<Transition> = ids.iter().map(|id| needs(id)).collect();
            deliver(&state.auth, &state.push.cfg, &all, 1, limiter, dispatcher).await
        };
        fake.refuse(&["live-token", "other"]);
        let t = look(&state, &mut Reminders::default(), Instant::now()).await;
        assert_eq!((t.failed, t.skipped), (2 * many, 0));
        let t = ask((0..many).map(|i| format!("q{i}")).collect()).await;
        assert_eq!((t.failed, t.skipped), (2 * many, 0));
        fake.refuse(&[]);
        assert_eq!(ask(vec!["question".into()]).await.sent, 2);
    }

    #[tokio::test]
    async fn a_device_told_late_does_not_restart_the_others_reminders() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_for_two(d.path(), &fake, Duration::ZERO).await;
        let devices = state.auth.push_tokens(None).unwrap();
        let mut r = Reminders::default();
        let t0 = Instant::now();
        let wait = Wait {
            session_id: "s0".into(),
            since: t0,
            baseline: false,
            paused: false,
        };
        let mut reminded: Vec<(u64, String)> = Vec::new();
        for m in 0..=180 {
            // `other` is refused for the first 50 minutes.
            fake.refuse(if m < 50 { &["other"] } else { &[] });
            let now = t0 + Duration::from_secs(60 * m);
            look(&state, &mut r, now).await;
            for due in r.due(now, std::slice::from_ref(&wait), &devices) {
                r.sent(&due);
                reminded.push((m, due.token));
            }
        }
        let of = |token: &str| -> Vec<u64> {
            let mine = reminded.iter().filter(|(_, t)| t == token);
            mine.map(|(m, _)| *m).collect()
        };
        assert_eq!(of("live-token"), [15, 30, 45]);
        // Told at 60: its own count from then.
        assert_eq!(of("other"), [15, 30, 45, 75, 90, 105]);
    }

    #[tokio::test]
    async fn a_settled_flag_leaves_the_notification_of_an_open_item() {
        use crate::fleet::server::assistant::store::{tests::held as an_item, Resolution};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        let store = state.assistant.as_ref().unwrap().store();
        let id = store.insert_item(&an_item("s0", "fp")).unwrap();
        held(&state, "s0", "fix-login").await;
        told(&fake, 1).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 2).await;
        state.settle_flag("s0").unwrap();
        a_tick().await;
        let so_far = ["Needs you", "Needs you: Plug in your iPhone"];
        assert_eq!(bodies(&fake), so_far, "the item is still open");
        store.resolve(id, Resolution::Answered, 1).unwrap();
        state.bump();
        told(&fake, 3).await;
        assert_eq!(bodies(&fake)[2], "clear");
    }

    #[tokio::test]
    async fn a_held_item_does_not_tell_of_a_settled_flag() {
        use crate::fleet::server::assistant::store::tests::held as an_item;
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        let store = state.assistant.as_ref().unwrap().store();
        store.insert_item(&an_item("s0", "fp")).unwrap();
        typing(&state);
        held(&state, "s0", "fix-login").await;
        state.raise_flag("s0", PLUG, false).unwrap();
        a_look().await;
        state.settle_flag("s0").unwrap();
        told(&fake, 1).await;
        assert_eq!(bodies(&fake), ["Needs you"]);
    }

    #[tokio::test]
    async fn a_flag_dismissed_while_its_machine_is_offline_clears_the_phone() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        // Last heard of longer ago than a machine may be silent.
        let mini = MachineReport {
            machine: "mini-1".into(),
            sessions: vec![info("s0", SessionState::Working, "claude-work", "Work")],
            ..MachineReport::default()
        };
        let long_ago = Instant::now() - Duration::from_secs(60);
        state.registry().report("mini-1", mini, long_ago);
        state.bump();
        assert_eq!(state.snapshot().offline_sessions.len(), 1);
        a_tick().await;
        assert_eq!(bodies(&fake).len(), 1, "it stays while the flag stands");
        state.dismiss_flag("s0", None).unwrap();
        told(&fake, 2).await;
        assert_eq!(bodies(&fake)[1], "clear");
    }

    #[tokio::test]
    async fn a_settled_flag_clears_the_phone() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(fake.messages().len(), 1, "it stays while the flag stands");
        state.settle_flag("s0").unwrap();
        told(&fake, 2).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs you: Plug in your iPhone", "clear"]);
    }

    #[tokio::test]
    async fn an_answered_question_leaves_the_flag_s_notification() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        s0(&state, SessionState::Blocked);
        told(&fake, 1).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        a_tick().await;
        s0(&state, SessionState::Working);
        a_tick().await;
        s0(&state, SessionState::Done);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs your input"], "no clear, no repeat");
        state.settle_flag("s0").unwrap();
        told(&fake, 2).await;
        assert_eq!(bodies(&fake)[1], "clear");
    }

    #[tokio::test]
    async fn a_closed_item_leaves_the_flag_s_notification() {
        use crate::fleet::server::assistant::store::{tests::held as an_item, Resolution};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        assert_eq!(
            state.assistant.as_ref().unwrap().push_claim("s0"),
            None,
            "no question was pushed"
        );
        let store = state.assistant.as_ref().unwrap().store();
        let id = store.insert_item(&an_item("s0", "fp")).unwrap();
        held(&state, "s0", "fix-login").await;
        told(&fake, 2).await;
        store.resolve(id, Resolution::Answered, 1).unwrap();
        state.bump();
        a_tick().await;
        assert_eq!(
            bodies(&fake),
            ["Needs you: Plug in your iPhone", "Needs you"]
        );
        state.settle_flag("s0").unwrap();
        told(&fake, 3).await;
        assert_eq!(bodies(&fake)[2], "clear");
    }

    #[test]
    fn what_shows_only_with_include_names() {
        for (event, named, generic) in [
            (
                PushEvent::NeedsInput,
                "Needs you: Plug in your iPhone",
                "A session needs you",
            ),
            (
                PushEvent::Reminder,
                "Still needs you: Plug in your iPhone",
                "A session still needs you",
            ),
        ] {
            let t = Transition {
                what: Some(PLUG.into()),
                ..labelled(event, "fix-login", "Work")
            };
            let n = Notice::of(&t, true, 2);
            assert_eq!((n.title.as_str(), n.body.as_str()), ("fix-login", named));
            assert_eq!(n.event, event.as_str(), "old apps know the event");
            let n = Notice::of(&t, false, 2);
            assert_eq!((n.title.as_str(), n.body.as_str()), ("pooltime", generic));
            for device in [legacy("t"), current("t"), drawing("t"), iphone("t")] {
                let m = n.message(&device).to_string();
                assert!(!m.contains("iPhone"), "{m}");
            }
        }
        let t = Transition {
            what: Some(PLUG.into()),
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        assert_eq!(
            Notice::of(&t, true, 1).classic_body(),
            "fix-login needs you: Plug in your iPhone"
        );
    }

    #[test]
    fn a_flag_bypasses_the_assistant_s_claim() {
        let now = Instant::now();
        let events = [PushEvent::NeedsInput];
        let t = |id: &str, what: Option<&str>, asks| Transition {
            session_id: id.into(),
            what: what.map(str::to_owned),
            asks,
            ..transition(PushEvent::NeedsInput, "fix-login")
        };
        let mut stash = HashMap::new();
        // A flag alone, and one raised in the step that asks: the question waits for the
        // assistant, the flag goes, and says nothing of the question.
        let all = vec![t("flag", Some(PLUG), false), t("both", Some(PLUG), true)];
        let (go, crowded) = intake(all.clone(), &events, |_| true, &mut stash, (2, 0), now);
        assert_eq!(
            go,
            [t("flag", Some(PLUG), false), t("both", Some(PLUG), false)]
        );
        assert!(crowded.is_empty());
        assert_eq!(stash.len(), 1);
        assert_eq!(stash["both"].transition, t("both", None, true));
        // Not claimed: one push tells of both.
        let (go, _) = intake(all.clone(), &events, |_| false, &mut stash, (2, 0), now);
        assert_eq!(go, all);
        // Nor does a full stash make it two.
        let mut stash = HashMap::new();
        for i in 0..STASH_MAX {
            stash_put(&mut stash, t(&format!("s{i}"), None, true), (1, 0), now);
        }
        let (go, crowded) = intake(all.clone(), &events, |_| true, &mut stash, (2, 0), now);
        assert_eq!(go, all);
        assert_eq!(crowded, ["both"]);
    }

    /// What "s0", with the flag [`PLUG`] up, is doing at a moment.
    #[derive(Clone, Copy, PartialEq)]
    enum Doing {
        /// Nothing but its poll.
        Polling,
        Work,
        Asking,
        /// Its machine is offline.
        Away,
        /// It works while the owner is at a view.
        Seen,
    }

    /// The minutes at which the owner is reminded of "s0" in `hours`, by what it is `doing` at
    /// each second.
    fn reminded(hours: u64, doing: impl Fn(u64) -> Doing) -> Vec<u64> {
        let t0 = Instant::now();
        let mut detector = Detector::default();
        let mut reminders = Reminders::default();
        let mut memo = HashMap::new();
        detector.next(
            &snap_of(vec![info("s0", SessionState::Working, "p", "P")]),
            t0,
        );
        let mut out = Vec::new();
        for s in (0..hours * 3600).step_by(10) {
            let now = t0 + Duration::from_secs(s);
            let doing = doing(s);
            let state = match doing {
                Doing::Asking => SessionState::Blocked,
                _ => SessionState::Working,
            };
            let mut one = info("s0", state, "p", "P");
            one.needs_you = Some(crate::fleet::proto::NeedsYou {
                what: PLUG.into(),
                blocked: doing == Doing::Polling,
                source: crate::fleet::proto::FlagSource::Agent,
                since: 1,
                ..Default::default()
            });
            let listed = (doing != Doing::Away).then_some(one);
            detector.next(&snap_of(listed.into_iter().collect()), now);
            let waits = unclaimed_waits(detector.waits(), |_| false, &mut memo, now);
            let waits = quiet_reminders(doing == Doing::Seen, waits, &mut reminders, now);
            let waits: Vec<Wait> = waits.into_iter().map(|(w, _)| w).collect();
            for due in reminders.due(now, &waits, &[current("phone")]) {
                reminders.sent(&due);
                reminders.reached(&due);
                out.push(s / 60);
            }
        }
        out
    }

    #[test]
    fn a_poll_started_over_and_over_is_reminded_of_three_times() {
        // Ten minutes each, and a short turn to start the next.
        let poll = |s| match s % 620 {
            0..600 => Doing::Polling,
            _ => Doing::Work,
        };
        assert_eq!(reminded(7, poll), [15, 30, 45]);
        // Woken every half hour, for a minute.
        let woken = |s| match s % 1800 {
            0..1740 => Doing::Polling,
            _ => Doing::Work,
        };
        assert_eq!(reminded(7, woken), [15, 30, 45]);
        // And at work when one is due: it goes once the flag blocks again.
        let late = |s| match s / 60 {
            10..20 | 25..100 => Doing::Work,
            _ => Doing::Polling,
        };
        assert_eq!(reminded(7, late), [20, 100, 115]);
        // A glimpse of a block, 45 minutes of work, then seven hours of it: what fell due
        // meanwhile is one, and the rest are spread over the block.
        let glimpse = |s| match s {
            0..60 => Doing::Polling,
            60..2760 => Doing::Work,
            _ => Doing::Polling,
        };
        assert_eq!(reminded(8, glimpse), [46, 61, 76]);
    }

    #[test]
    fn what_a_flag_s_reminders_count_from() {
        // Its machine was away: no more than three all the same.
        let away = |s| match s / 60 {
            20..25 | 50..60 | 90..95 => Doing::Away,
            _ => Doing::Polling,
        };
        assert_eq!(reminded(3, away), [15, 30, 45]);
        // The owner was at a view until minute 60, while it worked: not at once when it blocks.
        let seen = |s| match s / 60 {
            0..2 => Doing::Polling,
            2..60 => Doing::Seen,
            60..65 => Doing::Work,
            _ => Doing::Polling,
        };
        assert_eq!(reminded(5, seen), [74, 89, 104]);
        // A question answered: afresh, as the question had reminders of its own.
        let asked = |s| match s / 60 {
            20..40 => Doing::Asking,
            _ => Doing::Polling,
        };
        assert_eq!(reminded(3, asked), [15, 35, 55, 70, 85]);
    }

    #[test]
    fn a_claimed_question_leaves_the_flag_s_reminders() {
        let t0 = Instant::now();
        let at = |s| t0 + Duration::from_secs(s);
        let w = |since, what: Option<&str>| {
            (
                Wait {
                    session_id: "s0".into(),
                    since,
                    baseline: false,
                    paused: false,
                },
                Transition {
                    session_id: "s0".into(),
                    what: what.map(str::to_owned),
                    ..transition(PushEvent::Reminder, "fix-login")
                },
            )
        };
        let waits = [w(at(60), None), w(at(10), Some(PLUG))];
        let mut memo = HashMap::new();
        let out = unclaimed_waits(&waits, |_| true, &mut memo, at(90));
        assert_eq!(out, [w(at(10), Some(PLUG))]);
        // Not claimed: one wait per session, the question's.
        let out = unclaimed_waits(&waits, |_| false, &mut memo, at(91));
        assert_eq!(out, [w(at(90), None)]);
    }

    /// Waits until the push loop has nothing held, or fails.
    async fn nothing_held(state: &FleetState) {
        for _ in 0..1000 {
            let sender = state.push.sender.as_ref().unwrap().lock().await;
            if sender.held.is_empty() {
                return;
            }
            drop(sender);
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("something is still held");
    }

    #[tokio::test]
    async fn news_goes_out_once_with_its_message_only_with_names() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let long = format!("Build\n 12  is green {}", "and so on ".repeat(30));
        assert_eq!(news(&state, "s0", &long).await, NewsOutcome::Sent);
        a_tick().await;
        let sent = fake.messages();
        assert_eq!(sent.len(), 1, "{sent:?}");
        let data = &sent[0]["data"];
        assert_eq!(
            (&data["event"], &data["title"]),
            (&json!("news"), &json!("fix-login"))
        );
        assert_eq!(
            (&data["category"], &data["channel"]),
            (&json!("needs_input"), &json!("waiting"))
        );
        let body = data["body"].as_str().unwrap();
        assert!(
            body.starts_with("Build 12 is green and so on and"),
            "{body}"
        );
        assert!((190..=200).contains(&body.chars().count()), "{body}");
        assert_eq!(
            news(&state, "s0", " \n ").await,
            NewsOutcome::Off,
            "nothing to say"
        );

        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = quiet_fleet(d.path(), &fake);
        add_device(&state, "old", Platform::Android, None);
        add_device(&state, "iphone", Platform::Ios, Some(PushPrefs::default()));
        let draws = PushPrefs {
            draws: true,
            ..PushPrefs::default()
        };
        add_device(&state, "draws", Platform::Android, Some(draws));
        s0(&state, SessionState::Working);
        assert_eq!(
            news(&state, "s0", "Build 12 is green").await,
            NewsOutcome::Sent
        );
        let sent = fake.messages();
        assert_eq!(sent.len(), 4);
        for m in sent {
            let text = m.to_string();
            assert!(
                !text.contains("green") && !text.contains("fix-login"),
                "{m}"
            );
            let shown = if m["token"] == "draws" {
                &m["data"]
            } else {
                &m["notification"]
            };
            assert_eq!(shown["title"], "pooltime");
            assert_eq!(shown["body"], "A session has news for you");
        }
    }

    #[test]
    fn an_app_that_draws_nothing_shows_news_after_the_session_s_name() {
        let n = News {
            session_id: "s0".into(),
            name: "fix-login".into(),
            profile_label: Some("Work".into()),
            message: "PR 12 is ready".into(),
            at: 1,
        };
        let classic = |profiles| Notice::news(&n, true, profiles).classic_body();
        assert_eq!(classic(1), "fix-login: PR 12 is ready");
        assert_eq!(classic(2), "Work · fix-login: PR 12 is ready");
    }

    #[tokio::test]
    async fn news_waits_while_the_owner_is_at_a_view() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        a_tick().await;
        assert!(bodies(&fake).is_empty(), "held: {:?}", bodies(&fake));
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["two · one"], "both, in one push");
        // Input at a view after it doesn't say that they saw it: it goes when they leave.
        typing(&state);
        assert_eq!(news(&state, "s0", "three").await, NewsOutcome::Held);
        for _ in 0..4 {
            a_look().await;
            typing(&state);
        }
        assert_eq!(bodies(&fake).len(), 1, "they are still there");
        told(&fake, 2).await;
        nothing_held(&state).await;
        a_tick().await;
        assert_eq!(bodies(&fake)[1..], ["three"], "once");
    }

    #[tokio::test]
    async fn news_of_a_session_that_is_gone_goes_and_stays() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        assert_eq!(news(&state, "s0", "All merged").await, NewsOutcome::Held);
        report(&state, vec![]);
        told(&fake, 1).await;
        nothing_held(&state).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["All merged"], "not cleared either");
    }

    #[tokio::test]
    async fn held_news_outlasts_a_restart() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let db = d.path().join("fleet.db");
        let start = |events: &[PushEvent]| {
            let cfg = PushCfg {
                events: events.to_vec(),
                ..fake.cfg(d.path())
            };
            let push = Push::from_cfg(&cfg).keep_news_in(Some(&db));
            push.sender.unwrap().into_inner().held
        };
        let all = [PushEvent::NeedsInput];
        let tell = |held: &mut gate::Held, id: &str, message: &str| {
            held.hold_news(News {
                session_id: id.into(),
                name: "fix-login".into(),
                profile_label: Some("Work".into()),
                message: message.into(),
                at: News::now(),
            })
        };
        let mut held = start(&all);
        assert!(held.is_empty());
        tell(&mut held, "s0", "one");
        let one = held.news_for("s0", "a").unwrap().at;
        held.news_reached("s0", "a", one);
        for m in ["two", "three", "two"] {
            tell(&mut held, "s0", m);
        }
        tell(&mut held, "s1", "tagged");
        tell(&mut held, "s2", "sent");
        held.news_reached("s2", "a", u64::MAX);
        held.settle_news("s2", &["a"]);
        held.retain_news(|id| id != "s1");
        let mut held = start(&all);
        assert!(!held.has_news("s1") && !held.has_news("s2"));
        let now = Instant::now();
        assert!(held.due_news(now, |_| false).is_empty(), "views come first");
        let soon = now + Duration::from_secs(61);
        assert!(held.due_news(soon, |_| true).is_empty(), "behind a wait");
        assert_eq!(held.due_news(soon, |_| false), ["s0"]);
        let a = held.news_for("s0", "a").unwrap();
        assert_eq!(a.message, "two · three", "it has the first");
        assert_eq!(a.profile_label.as_deref(), Some("Work"));
        let b = held.news_for("s0", "b").unwrap();
        assert_eq!(b.message, "two · three · one");
        // A key that can't be read for now loses nothing.
        let broken = PushCfg {
            service_account: Some(d.path().join("gone.json")),
            events: all.to_vec(),
            ..fake.cfg(d.path())
        };
        let push = Push::from_cfg(&broken).keep_news_in(Some(&db));
        assert!(!push.active());
        assert!(start(&all).has_news("s0"));
        // Without news among the events, it is forgotten.
        assert!(start(&[PushEvent::Finished]).is_empty());
        assert!(start(&all).is_empty());
    }

    #[tokio::test]
    async fn a_phone_that_fails_doesn_t_make_the_other_repeat_news() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        add_device(&state, "other", Platform::Ios, Some(PushPrefs::default()));
        fake.refuse(&["other"]);
        for m in ["one", "two", "three"] {
            assert_eq!(news(&state, "s0", m).await, NewsOutcome::Sent);
        }
        let got = to(&fake, "live-token").into_iter();
        let got: Vec<_> = got.map(|m| m["data"]["body"].clone()).collect();
        assert_eq!(got, ["one", "two", "three"]);
        let sender = state.push.sender.as_ref().unwrap().lock().await;
        let left = sender.held.news_for("s0", "other").unwrap().message;
        assert_eq!(left, "three · two · one");
    }

    #[tokio::test]
    async fn news_waits_for_a_phone_to_register_again() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        // Its token changed, and the app has not told the new one yet.
        state.auth.push_drop("live-token").unwrap();
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        told_nothing_for_a_while(&fake).await;
        let draws = PushPrefs {
            draws: true,
            ..PushPrefs::default()
        };
        add_device(&state, "anew", Platform::Android, Some(draws));
        told(&fake, 1).await;
        nothing_held(&state).await;
        assert_eq!(bodies(&fake), ["two · one"]);
    }

    async fn told_nothing_for_a_while(fake: &fake::FakeFcm) {
        tokio::time::sleep(Duration::from_millis(3500)).await;
        assert!(bodies(fake).is_empty(), "{:?}", bodies(fake));
    }

    #[tokio::test]
    async fn a_reminder_waits_until_the_news_has_stood() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        let mut reminders = Reminders::default();
        remind_of_flag(&state, &mut reminders).await;
        assert_eq!(bodies(&fake), ["one"]);
        let key = ("live-token".to_string(), "s0".to_string());
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        sender.dispatcher.news.get_mut(&key).unwrap().0 -= NEWS_FRESH;
        drop(sender);
        remind_of_flag(&state, &mut reminders).await;
        assert_eq!(bodies(&fake)[1..], ["Still needs you: Plug in your iPhone"]);
    }

    #[tokio::test]
    async fn news_raises_no_flag() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        assert_eq!(
            news(&state, "s0", "Build 12 is green").await,
            NewsOutcome::Sent
        );
        assert_eq!(state.snapshot().sessions[0].info.needs_you, None);
        // Nor does it end with anything the session does: it stays until replaced.
        s0(&state, SessionState::Stopped);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Build 12 is green"]);
        // A flag that says the same is still told.
        state.raise_flag("s0", "Build 12 is green", false).unwrap();
        told(&fake, 2).await;
        assert_eq!(bodies(&fake)[1], "Needs you: Build 12 is green");
    }

    #[tokio::test]
    async fn news_of_an_automated_session_is_off() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        // Tagged while its news is held: that is dropped too.
        typing(&state);
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        state.tag("s0", Some(Default::default())).unwrap();
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Off);
        nothing_held(&state).await;
        assert_eq!(news(&state, "s0", "three").await, NewsOutcome::Off);
        assert!(bodies(&fake).is_empty(), "{:?}", bodies(&fake));
    }

    #[tokio::test]
    async fn news_no_phone_takes_is_in_the_views_only() {
        let fake = fake::fake_fcm().await;
        let off = |change: fn(&mut PushCfg), prefs: PushPrefs| {
            let d = tempfile::tempdir().unwrap();
            let state = fleet_with(d.path(), &fake, false, Some(prefs), change);
            s0(&state, SessionState::Working);
            // Held for nobody, either.
            typing(&state);
            (d, state)
        };
        let all = PushPrefs::default();
        let no_needs = PushPrefs {
            needs_input: false,
            ..all
        };
        for (change, prefs) in [
            ((|p| p.enabled = false) as fn(&mut PushCfg), all),
            (|p| p.events = vec![PushEvent::Finished], all),
            (|_| {}, no_needs),
        ] {
            let (_d, state) = off(change, prefs);
            assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Shown);
        }
        let (_d, state) = off(|_| {}, all);
        assert_eq!(news(&state, "gone", "one").await, NewsOutcome::Off);
        assert!(fake.messages().is_empty());
    }

    #[tokio::test]
    async fn news_within_the_interval_goes_later_with_the_newest_text() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let every = Duration::from_secs(4);
        let state = flag_fleet_every(d.path(), &fake, false, every).await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        let first = Instant::now();
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        assert_eq!(news(&state, "s0", "three").await, NewsOutcome::Held);
        a_tick().await;
        assert_eq!(bodies(&fake), ["one"]);
        told(&fake, 2).await;
        assert!(first.elapsed() > every - Duration::from_millis(500));
        a_tick().await;
        assert_eq!(bodies(&fake), ["one", "three · two"]);
        // A question that comes meanwhile is not covered by the older news, which goes after it.
        assert_eq!(news(&state, "s0", "four").await, NewsOutcome::Held);
        s0(&state, SessionState::Blocked);
        told(&fake, 3).await;
        tokio::time::sleep(every + Duration::from_millis(500)).await;
        assert_eq!(bodies(&fake)[2..], ["Needs your input"]);
        s0(&state, SessionState::Working);
        told(&fake, 4).await;
        a_tick().await;
        assert_eq!(bodies(&fake)[3..], ["four"], "in its place, not cleared");
    }

    #[tokio::test]
    async fn with_no_cool_off_input_at_a_view_drops_no_news() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = fleet_with(d.path(), &fake, false, Some(PushPrefs::default()), |p| {
            p.idle_after = Duration::ZERO;
            p.include_names = true;
            p.min_interval = Duration::from_secs(2);
        });
        s0(&state, SessionState::Working);
        state.start_push();
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        typing(&state);
        fake.wait_for(2).await;
        nothing_held(&state).await;
        let last = &fake.messages()[1]["notification"]["body"];
        assert_eq!(last, "fix-login: two");
    }

    #[tokio::test]
    async fn news_past_the_cap_or_that_failed_goes_later() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let sender = || state.push.sender.as_ref().unwrap().lock();
        while (sender().await.limiter).allow_catch_up("live-token", Instant::now()) {}
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        a_tick().await;
        assert!(bodies(&fake).is_empty());
        sender().await.limiter.forget("live-token");
        told(&fake, 1).await;
        assert_eq!(bodies(&fake), ["one"]);
        fake.refuse(&["live-token"]);
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        fake.refuse(&[]);
        a_tick().await;
        assert_eq!(bodies(&fake), ["one"], "not at once");
        sender().await.limiter.retry_now(&news_key("s0"));
        told(&fake, 2).await;
        nothing_held(&state).await;
        assert_eq!(bodies(&fake), ["one", "two"]);
    }

    #[tokio::test]
    async fn news_in_place_of_a_wait_s_notification_stays_when_the_wait_ends() {
        use crate::fleet::server::assistant::store::{tests::held as an_item, Resolution};
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, true).await;
        // A flag.
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        a_tick().await;
        assert_eq!(bodies(&fake).len(), 2, "no clear: {:?}", bodies(&fake));
        state.settle_flag("s0").unwrap();
        a_tick().await;
        // A question.
        s0(&state, SessionState::Blocked);
        told(&fake, 3).await;
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Sent);
        a_tick().await;
        s0(&state, SessionState::Working);
        a_tick().await;
        // The assistant's item.
        let store = state.assistant.as_ref().unwrap().store();
        let id = store.insert_item(&an_item("s0", "fp")).unwrap();
        held(&state, "s0", "fix-login").await;
        assert_eq!(news(&state, "s0", "three").await, NewsOutcome::Sent);
        a_tick().await;
        store.resolve(id, Resolution::Answered, 1).unwrap();
        state.bump();
        a_tick().await;
        // Nor with the session.
        report(&state, vec![]);
        a_tick().await;
        assert_eq!(
            bodies(&fake),
            [
                "Needs you: Plug in your iPhone",
                "one",
                "Needs your input",
                "two",
                "Needs you",
                "three"
            ]
        );
    }

    #[tokio::test]
    async fn news_right_after_an_answer_is_not_cleared_with_the_question() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        s0(&state, SessionState::Blocked);
        told(&fake, 1).await;
        // Before the push loop sees the answer: it takes the lock only after this.
        let working = vec![info("s0", SessionState::Working, "claude-work", "Work")];
        let mini = MachineReport {
            machine: "mini-1".into(),
            sessions: working,
            ..MachineReport::default()
        };
        state.registry().report("mini-1", mini, Instant::now());
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs your input", "one"]);
    }

    #[tokio::test]
    async fn held_news_gives_way_to_a_wait_but_not_to_a_finish() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        typing(&state);
        s0(&state, SessionState::Blocked);
        a_look().await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        told(&fake, 1).await;
        a_tick().await;
        assert_eq!(bodies(&fake), ["Needs your input"]);
        s0(&state, SessionState::Working);
        told(&fake, 2).await;
        a_tick().await;
        assert_eq!(bodies(&fake)[1..], ["one"], "after it, in its place");
        // It says more than the "Finished" that follows it.
        typing(&state);
        assert_eq!(news(&state, "s0", "two").await, NewsOutcome::Held);
        s0(&state, SessionState::Done);
        told(&fake, 3).await;
        a_tick().await;
        assert_eq!(bodies(&fake)[2..], ["two"]);
    }

    #[tokio::test]
    async fn a_finish_does_not_replace_recent_news() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let of = |id: &str, s| info(id, s, "claude-work", "Work");
        let (working, done) = (SessionState::Working, SessionState::Done);
        report(&state, vec![of("s0", working), of("s1", working)]);
        a_tick().await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        // A phone the news did not reach, and a session without any, get the finish.
        add_device(
            &state,
            "other",
            Platform::Android,
            Some(PushPrefs::default()),
        );
        report(&state, vec![of("s0", done), of("s1", done)]);
        fake.wait_for(4).await;
        a_tick().await;
        let got = |token: &str| -> Vec<(Value, Value)> {
            to(&fake, token)
                .iter()
                .map(|m| (m["data"]["event"].clone(), m["data"]["session"].clone()))
                .filter(|(e, _)| e != "clear")
                .collect()
        };
        let finished = |id: &str| (json!("finished"), json!(id));
        let first = [(json!("news"), json!("s0")), finished("s1")];
        assert_eq!(got("live-token"), first);
        assert_eq!(got("other"), [finished("s0"), finished("s1")]);
        // Nor does a finish held while the owner is at a view.
        report(&state, vec![of("s0", working), of("s1", done)]);
        a_tick().await;
        typing(&state);
        report(&state, vec![of("s0", done), of("s1", done)]);
        a_look().await;
        assert_eq!(got("other").len(), 2, "held");
        nothing_held(&state).await;
        assert_eq!(got("live-token"), first);
        assert_eq!(got("other").len(), 3);
        // One that comes later goes.
        report(&state, vec![of("s0", working), of("s1", done)]);
        a_tick().await;
        let mut sender = state.push.sender.as_ref().unwrap().lock().await;
        let shown = ("live-token".to_string(), "s0".to_string());
        sender.dispatcher.news.get_mut(&shown).unwrap().1 -= NEWS_FRESH;
        drop(sender);
        let before = fake.messages().len();
        report(&state, vec![of("s0", done), of("s1", done)]);
        fake.wait_for(before + 2).await;
        assert_eq!(got("live-token")[2..], [finished("s0")]);
    }

    #[tokio::test]
    async fn a_finish_goes_once_a_question_replaced_the_news() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        s0(&state, SessionState::Blocked);
        told(&fake, 2).await;
        s0(&state, SessionState::Working);
        told(&fake, 3).await;
        s0(&state, SessionState::Done);
        told(&fake, 4).await;
        assert_eq!(
            bodies(&fake),
            ["one", "Needs your input", "clear", "Finished"]
        );
    }

    #[tokio::test]
    async fn a_finish_does_not_replace_news_that_took_a_flag_s_place() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        state.raise_flag("s0", PLUG, false).unwrap();
        told(&fake, 1).await;
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Sent);
        state.settle_flag("s0").unwrap();
        s0(&state, SessionState::Done);
        a_tick().await;
        assert_eq!(bodies(&fake)[1..], ["one"]);
    }

    #[tokio::test]
    async fn a_held_finish_goes_to_a_device_that_does_not_take_the_news() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let finished_only = PushPrefs {
            needs_input: false,
            ..PushPrefs::default()
        };
        add_device(&state, "other", Platform::Android, Some(finished_only));
        typing(&state);
        assert_eq!(news(&state, "s0", "one").await, NewsOutcome::Held);
        s0(&state, SessionState::Done);
        a_look().await;
        assert!(bodies(&fake).is_empty(), "held: {:?}", bodies(&fake));
        told(&fake, 2).await;
        nothing_held(&state).await;
        let events = |token: &str| -> Vec<Value> {
            let sent = to(&fake, token).into_iter();
            sent.map(|m| m["data"]["event"].clone())
                .filter(|e| e != "clear")
                .collect()
        };
        assert_eq!(events("live-token"), ["news"]);
        assert_eq!(events("other"), ["finished"]);
    }

    #[tokio::test]
    async fn only_the_first_of_the_news_held_sounds() {
        let fake = fake::fake_fcm().await;
        let d = tempfile::tempdir().unwrap();
        let state = flag_fleet(d.path(), &fake, false).await;
        let at = |id: &str| info(id, SessionState::Working, "claude-work", "Work");
        report(&state, vec![at("s0"), at("s1")]);
        typing(&state);
        news(&state, "s0", "one").await;
        news(&state, "s1", "two").await;
        told(&fake, 2).await;
        let sent = fake.messages();
        let silent: Vec<_> = sent
            .iter()
            .filter(|m| m["data"]["event"] == "news")
            .map(|m| (m["data"]["body"].clone(), m["data"]["silent"].clone()))
            .collect();
        assert_eq!(
            silent,
            [
                (json!("one"), json!("false")),
                (json!("two"), json!("true"))
            ]
        );
    }
}
