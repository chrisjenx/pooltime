//! Wiring: host events → the card machine → Slack; Socket Mode interactions → host calls.
//!
//! One loop owns the timeline (events, timers, card effects, watches, Home tab, self-check).
//! Interactions run as their own tasks so a modal opens within Slack's 3 s trigger window
//! whatever the loop is doing; they hand card effects back to the loop.

use std::collections::{BTreeMap, BTreeSet, HashMap};
use std::hash::{Hash, Hasher};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::Duration;

use anyhow::{anyhow, Context, Result};
use base64::Engine;
use pooltime_plugin::{events, Event, Host, Peek, Plugin, Question, Session, StartParams};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};
use tokio::sync::{mpsc, Notify};
use tokio::time::Instant;

use crate::blocks::{self, CardView};
use crate::cards::{self, Effect, Inputs, Machine, Timing};
use crate::config::{Owner, QuietSetting, Settings};
use crate::defer::{self, PushCache};
use crate::mrkdwn::{self, esc, Links};
use crate::quiet;
use crate::redact::{cut, redact};
use crate::slack::api::{Api, ApiError};
use crate::slack::socket::{self, AckHook, Envelope, Logger, SlackTransport, Transport};

/// Edits of a watch message at most this often.
pub const WATCH_THROTTLE_MS: u64 = 2_000;
pub const WATCH_MS: u64 = 30 * 60_000;
pub const WATCH_TOOLS: u32 = 12;
/// Home tab activity changes at most this often (state changes publish at once).
pub const HOME_THROTTLE_MS: u64 = 15_000;
/// Presence (D13): host input within this long …
pub const ACTIVE_IDLE_SECS: u64 = 180;
/// … and the owner typed into the session within this long (or it is attached).
pub const RECENT_TYPED_MS: u64 = 5 * 60_000;
pub const MAX_IMAGES: usize = 4;
/// A file comes as base64 in one message of at most 8 MiB.
pub const MAX_IMAGE_BYTES: u64 = 6_000_000;
/// Socket Mode may drop briefly while reconnecting; only a longer outage is a problem.
pub const SOCKET_GRACE: Duration = Duration::from_secs(300);
/// First self-check after start.
pub const FIRST_CHECK_MS: u64 = 60_000;

/// A card in the DM, persisted in the KV store as `card/<session>`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct CardRec {
    pub channel: String,
    pub ts: String,
    pub sig: String,
    pub posted_at: u64,
    pub remind_at: Option<u64>,
    /// The bot's replies in its thread.
    pub replies: Vec<String>,
    /// The owner's replies in its thread (deleted with the user token).
    pub yours: Vec<String>,
    /// Uploaded files and the local paths they came from.
    pub files: Vec<String>,
    pub images: Vec<String>,
}

/// A live watch message, persisted as `watch/<session>` so a restart can delete it.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct WatchRec {
    pub channel: String,
    pub ts: String,
    pub until: u64,
    #[serde(skip)]
    pub last_key: String,
    #[serde(skip)]
    pub last_edit: u64,
}

/// A delete that failed (Slack unreachable), retried by the self-check.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Undeleted {
    /// `bot` or `yours` (a message, deleted with that token) or `file`.
    pub kind: String,
    pub channel: String,
    pub id: String,
}

/// Plugin-wide state persisted as `state`.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
struct Saved {
    channel: Option<String>,
    health_ts: Option<String>,
    home_seen: bool,
    undeleted: Vec<Undeleted>,
}

/// A `dnd.info` reading: Do Not Disturb windows, or why Slack couldn't be read.
type DndReading = Result<Vec<(f64, f64)>, String>;

struct State {
    sessions: BTreeMap<String, Session>,
    peeks: HashMap<String, Peek>,
    cards: Machine,
    recs: HashMap<String, CardRec>,
    /// Thread root ts → session.
    threads: HashMap<String, String>,
    watches: HashMap<String, WatchRec>,
    /// Effects from interactions, run by the loop.
    pending: Vec<Effect>,
    saved: Saved,
    home_dirty: bool,
    home_states: String,
    home_sig: String,
    home_published: u64,
    next_check: u64,
    /// The host's session source: (ok, error).
    source: (bool, Option<String>),
    dnd: Option<(u64, DndReading)>,
    no_uploads: bool,
    /// Questions of open Answer… modals (`session:tool_use_id`), for validation in the ack.
    modal_questions: HashMap<String, Vec<Question>>,
    /// The last `host.push` reading.
    push: PushCache,
    /// Whether the last reading deferred to the app (logged when it changes).
    deferring: Option<bool>,
}

pub struct App {
    host: Host,
    api: Api,
    bot: String,
    user_token: Option<String>,
    has_app_token: bool,
    settings: Settings,
    owner: String,
    epoch_ms: u64,
    start: Instant,
    state: Mutex<State>,
    wake: Notify,
    socket: Arc<socket::Status>,
}

fn wall_ms() -> u64 {
    std::time::SystemTime::now()
        .duration_since(std::time::UNIX_EPOCH)
        .map(|d| d.as_millis() as u64)
        .unwrap_or(0)
}

fn s(v: &Value, k: &str) -> Option<String> {
    v.get(k)
        .and_then(Value::as_str)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

fn ptr(v: &Value, p: &str) -> Option<String> {
    v.pointer(p)
        .and_then(Value::as_str)
        .filter(|x| !x.is_empty())
        .map(str::to_string)
}

/// The card's signature: what it shows that matters (needs, the open question, the latest text).
pub fn signature(sess: &Session, peek: Option<&Peek>) -> String {
    let mut h = std::collections::hash_map::DefaultHasher::new();
    peek.and_then(|p| p.said.last()).hash(&mut h);
    let q = peek
        .and_then(|p| p.question.as_ref())
        .map(|q| q.tool_use_id.as_str())
        .unwrap_or("");
    format!(
        "{}|{q}|{:x}",
        sess.needs.as_deref().unwrap_or(""),
        h.finish()
    )
}

/// Spec D13: the owner is in the session.
pub fn present(idle_secs: Option<u64>, peek: &Peek, now_ms: u64) -> bool {
    let typed = peek
        .last_user_at
        .is_some_and(|t| now_ms.saturating_sub(t) < RECENT_TYPED_MS);
    match idle_secs {
        Some(i) => i < ACTIVE_IDLE_SECS && (peek.attached || typed),
        None => peek.attached && typed,
    }
}

fn owner_of(kind: &str, p: &Value) -> Option<String> {
    if kind == "events_api" {
        ptr(p, "/event/user")
    } else {
        ptr(p, "/user/id").or_else(|| s(p, "user_id"))
    }
}

impl App {
    fn st(&self) -> MutexGuard<'_, State> {
        self.state.lock().unwrap_or_else(|p| p.into_inner())
    }

    pub fn now(&self) -> u64 {
        self.epoch_ms + self.start.elapsed().as_millis() as u64
    }

    fn log(&self, level: &str, msg: &str) {
        self.host.log(level, &redact(msg));
    }

    async fn bot(&self, method: &str, body: Value) -> Result<Value, ApiError> {
        self.api.call(method, &self.bot, &body).await
    }

    fn links(&self, sess: &Session) -> Links {
        Links::new(
            sess.github_repo(),
            self.settings.linear_workspace.as_deref(),
            self.settings.linear_prefix.as_deref(),
        )
    }

    // --- persistence --------------------------------------------------------------------

    async fn save(&self) {
        let saved = self.st().saved.clone();
        if let Err(e) = self
            .host
            .kv_set("state", serde_json::to_value(saved).unwrap_or_default())
            .await
        {
            self.log("warn", &format!("kv state: {e}"));
        }
    }

    async fn save_card(&self, sid: &str) {
        let rec = self.st().recs.get(sid).cloned();
        let key = format!("card/{sid}");
        let r = match rec {
            Some(r) => {
                self.host
                    .kv_set(&key, serde_json::to_value(r).unwrap_or_default())
                    .await
            }
            None => self.host.kv_delete(&key).await,
        };
        if let Err(e) = r {
            self.log("warn", &format!("kv {key}: {e}"));
        }
    }

    /// The DM with the owner.
    async fn channel(&self) -> Result<String, ApiError> {
        if let Some(c) = self.st().saved.channel.clone() {
            return Ok(c);
        }
        let res = self
            .bot("conversations.open", json!({"users": self.owner}))
            .await?;
        let c = ptr(&res, "/channel/id").ok_or_else(|| ApiError {
            method: "conversations.open".into(),
            kind: crate::slack::api::ErrorKind::Transport("no channel id".into()),
        })?;
        self.st().saved.channel = Some(c.clone());
        self.save().await;
        Ok(c)
    }

    // --- host data ----------------------------------------------------------------------

    async fn peek(&self, sid: &str) -> Peek {
        match self.host.peek(sid, Some(WATCH_TOOLS)).await {
            Ok(p) => {
                self.st().peeks.insert(sid.to_string(), p.clone());
                p
            }
            Err(e) => {
                self.log("debug", &format!("peek {sid}: {e}"));
                self.st().peeks.get(sid).cloned().unwrap_or_default()
            }
        }
    }

    fn session(&self, sid: &str) -> Option<Session> {
        self.st().sessions.get(sid).cloned()
    }

    // --- events -------------------------------------------------------------------------

    async fn on_event(&self, e: Event) {
        match e.kind.as_str() {
            events::SOURCE_STATUS => {
                let ok = e.ok.unwrap_or(true);
                if !ok {
                    self.log(
                        "warn",
                        &format!("session source: {}", e.error.as_deref().unwrap_or("down")),
                    );
                }
                self.st().source = (ok, e.error);
            }
            events::SESSION_REMOVED => {
                let Some(sess) = e.session else { return };
                let effects = {
                    let mut st = self.st();
                    st.sessions.remove(&sess.session_id);
                    st.peeks.remove(&sess.session_id);
                    st.home_dirty = true;
                    st.cards.removed(&sess.session_id)
                };
                self.exec(effects).await;
                self.end_watch(&sess.session_id).await;
            }
            events::SESSION_ADDED
            | events::SESSION_CHANGED
            | events::SESSION_WAITING
            | events::SESSION_FINISHED => {
                let Some(sess) = e.session else { return };
                self.upsert(sess, e.peek, e.kind == events::SESSION_WAITING)
                    .await;
            }
            _ => {}
        }
    }

    /// A session's new snapshot (with the peek a waiting event carries).
    async fn upsert(&self, sess: Session, peek: Option<Peek>, fresh: bool) {
        let sid = sess.session_id.clone();
        let waiting = sess.waiting();
        {
            let mut st = self.st();
            st.home_dirty = true;
            if let Some(p) = &peek {
                st.peeks.insert(sid.clone(), p.clone());
            }
            st.sessions.insert(sid.clone(), sess.clone());
        }
        let have_peek = self.st().peeks.contains_key(&sid);
        let peek = match peek {
            Some(p) => Some(p),
            None if waiting && (fresh || !have_peek) => Some(self.peek(&sid).await),
            None => self.st().peeks.get(&sid).cloned(),
        };
        let effects = {
            let mut st = self.st();
            let sig = if waiting {
                signature(&sess, peek.as_ref())
            } else {
                st.cards
                    .entry(&sid)
                    .map(|e| e.sig.clone())
                    .unwrap_or_default()
            };
            let now = self.now();
            st.cards.observe(&sid, waiting, &sig, now)
        };
        self.exec(effects).await;
        self.wake.notify_one();
    }

    // --- card effects -------------------------------------------------------------------

    async fn exec(&self, effects: Vec<Effect>) {
        for e in effects {
            match e {
                Effect::Post(sid) => self.post_card(&sid, false).await,
                Effect::Repost(sid) => {
                    self.delete_card(&sid).await;
                    self.post_card(&sid, true).await;
                    self.log("info", &format!("reminded {sid}"));
                }
                Effect::Update(sid) => self.update_card(&sid).await,
                Effect::Delete(sid) => self.delete_card(&sid).await,
            }
        }
    }

    fn render(&self, sid: &str) -> Option<(Vec<Value>, String, String, Session, Peek)> {
        let st = self.st();
        let sess = st.sessions.get(sid)?.clone();
        let peek = st.peeks.get(sid).cloned().unwrap_or_default();
        let profiles = blocks::profile_count(st.sessions.values());
        let waited = st
            .cards
            .entry(sid)
            .map(|e| self.now().saturating_sub(e.wait_since) / 1000)
            .unwrap_or(0);
        drop(st);
        let links = self.links(&sess);
        let (blocks, text) = blocks::card(
            &sess,
            Some(&peek),
            &CardView {
                links: &links,
                waited_secs: waited,
                profiles,
            },
        );
        let sig = signature(&sess, Some(&peek));
        Some((blocks, text, sig, sess, peek))
    }

    async fn post_card(&self, sid: &str, reminder: bool) {
        let Some((blocks, text, sig, sess, peek)) = self.render(sid) else {
            self.st().cards.removed(sid);
            return;
        };
        let posted = match self.channel().await {
            Ok(ch) => self
                .bot(
                    "chat.postMessage",
                    json!({"channel": ch, "text": text, "blocks": blocks, "unfurl_links": false}),
                )
                .await
                .map(|r| (ch, s(&r, "ts").unwrap_or_default())),
            Err(e) => Err(e),
        };
        let (channel, ts) = match posted {
            Ok(p) => p,
            Err(e) => {
                self.log("warn", &format!("card for {sid}: {e}"));
                let now = self.now();
                self.st().cards.post_failed(sid, now);
                return;
            }
        };
        let now = self.now();
        let keep = self.st().cards.posted_ok(sid, now);
        if !keep {
            let _ = self
                .bot("chat.delete", json!({"channel": channel, "ts": ts}))
                .await;
            return;
        }
        {
            let mut st = self.st();
            let remind_at = match st.cards.entry(sid).map(|e| &e.phase) {
                Some(cards::Phase::Posted { remind_at, .. }) => *remind_at,
                _ => None,
            };
            st.threads.insert(ts.clone(), sid.to_string());
            st.recs.insert(
                sid.to_string(),
                CardRec {
                    channel,
                    ts,
                    sig,
                    posted_at: now,
                    remind_at,
                    ..CardRec::default()
                },
            );
        }
        if !reminder {
            let escalated = self.st().cards.entry(sid).is_some_and(|e| e.escalated);
            let what = if escalated { "escalated card" } else { "card" };
            self.log(
                "info",
                &format!("{what} for {sid} ({} on {})", sess.name, sess.machine),
            );
        }
        self.upload_images(sid, &sess, &peek).await;
        self.save_card(sid).await;
    }

    async fn update_card(&self, sid: &str) {
        let Some(rec) = self.st().recs.get(sid).cloned() else {
            return;
        };
        let Some((blocks, text, sig, sess, peek)) = self.render(sid) else {
            return;
        };
        match self
            .bot(
                "chat.update",
                json!({"channel": rec.channel, "ts": rec.ts, "text": text, "blocks": blocks}),
            )
            .await
        {
            Ok(_) => {
                if let Some(r) = self.st().recs.get_mut(sid) {
                    r.sig = sig;
                }
                self.upload_images(sid, &sess, &peek).await;
                self.save_card(sid).await;
            }
            Err(e) => self.log("warn", &format!("card update for {sid}: {e}")),
        }
    }

    /// Delete the card, its replies and uploads (and the owner's replies with the user token).
    async fn delete_card(&self, sid: &str) {
        let Some(rec) = ({
            let mut st = self.st();
            let rec = st.recs.remove(sid);
            if let Some(r) = &rec {
                st.threads.remove(&r.ts);
            }
            rec
        }) else {
            return;
        };
        let mut items: Vec<Undeleted> = Vec::new();
        let mut add = |kind: &str, id: &str| {
            items.push(Undeleted {
                kind: kind.into(),
                channel: rec.channel.clone(),
                id: id.into(),
            })
        };
        rec.files.iter().for_each(|f| add("file", f));
        if self.user_token.is_some() {
            rec.yours.iter().for_each(|ts| add("yours", ts));
        }
        rec.replies
            .iter()
            .chain(std::iter::once(&rec.ts))
            .for_each(|ts| add("bot", ts));
        let mut failed = Vec::new();
        for u in items {
            if !self.delete_item(&u).await {
                failed.push(u);
            }
        }
        if !failed.is_empty() {
            push_undeleted(&mut self.st().saved.undeleted, failed);
            self.save().await;
        }
        self.save_card(sid).await;
    }

    /// True once the item is gone (deleted now, or already).
    async fn delete_item(&self, u: &Undeleted) -> bool {
        let res = match u.kind.as_str() {
            "file" => self.bot("files.delete", json!({"file": u.id})).await,
            "yours" => match &self.user_token {
                Some(t) => {
                    self.api
                        .call("chat.delete", t, &json!({"channel": u.channel, "ts": u.id}))
                        .await
                }
                None => return true,
            },
            _ => {
                self.bot("chat.delete", json!({"channel": u.channel, "ts": u.id}))
                    .await
            }
        };
        match res {
            Ok(_) => true,
            Err(e) if e.already_gone() => true,
            Err(e) => {
                self.log("warn", &format!("delete {} {}: {e}", u.kind, u.id));
                false
            }
        }
    }

    /// Put the session's not-yet-shared local images in its card's thread.
    async fn upload_images(&self, sid: &str, sess: &Session, peek: &Peek) {
        let (channel, ts, done) = {
            let st = self.st();
            if st.no_uploads {
                return;
            }
            let Some(r) = st.recs.get(sid) else { return };
            (r.channel.clone(), r.ts.clone(), r.images.clone())
        };
        let machine = if peek.machine.is_empty() {
            &sess.machine
        } else {
            &peek.machine
        };
        let todo: Vec<&String> = peek
            .images
            .iter()
            .filter(|p| mrkdwn::is_image(p) && !done.contains(p))
            .take(MAX_IMAGES.saturating_sub(done.len()))
            .collect();
        for path in todo {
            let file = match self.host.read_file(machine, path).await {
                Ok(f) if f.bytes <= MAX_IMAGE_BYTES => f,
                Ok(_) => continue,
                Err(e) => {
                    self.log("debug", &format!("image {path}: {e}"));
                    continue;
                }
            };
            let Ok(bytes) = base64::engine::general_purpose::STANDARD.decode(file.data) else {
                continue;
            };
            if bytes.len() as u64 > MAX_IMAGE_BYTES {
                continue;
            }
            let name = path.rsplit('/').next().unwrap_or("image").to_string();
            match self
                .api
                .upload(&self.bot, &channel, &ts, &name, bytes)
                .await
            {
                Ok(id) => {
                    if let Some(r) = self.st().recs.get_mut(sid) {
                        r.images.push(path.clone());
                        r.files.push(id);
                    }
                }
                Err(e) => {
                    self.log("warn", &format!("image upload for {sid}: {e}"));
                    if e.code() == Some("missing_scope") {
                        self.st().no_uploads = true;
                        self.note(sid, ":frame_with_picture: Mocks can't be shown here until the Slack app has the `files:write` scope: update it from the Claude Jobs app manifest and reinstall.").await;
                    }
                    return;
                }
            }
        }
    }

    /// Something the owner should know about a session: in its card's thread when it has one,
    /// else in the DM.
    async fn note(&self, sid: &str, text: &str) {
        let card = self
            .st()
            .recs
            .get(sid)
            .map(|r| (r.channel.clone(), r.ts.clone()));
        let msg = match &card {
            Some((ch, ts)) => json!({"channel": ch, "thread_ts": ts, "text": text}),
            None => match self.channel().await {
                Ok(ch) => json!({"channel": ch, "text": text}),
                Err(e) => return self.log("warn", &format!("note: {e}")),
            },
        };
        match self.bot("chat.postMessage", msg).await {
            Ok(res) if card.is_some() => {
                if let (Some(r), Some(ts)) = (self.st().recs.get_mut(sid), s(&res, "ts")) {
                    r.replies.push(ts);
                }
                self.save_card(sid).await;
            }
            Ok(_) => {}
            Err(e) => self.log("warn", &format!("note: {e}")),
        }
    }

    // --- timers -------------------------------------------------------------------------

    /// When the loop must wake next.
    fn next_deadline(&self) -> u64 {
        let now = self.now();
        let st = self.st();
        let mut next = now + 60_000;
        next = next.min(st.next_check);
        if let Some(d) = st.cards.next_deadline() {
            next = next.min(d);
        }
        for w in st.watches.values() {
            next = next.min(w.until).min(w.last_edit + WATCH_THROTTLE_MS);
        }
        if st.saved.home_seen && st.home_dirty {
            next = next.min(st.home_published + HOME_THROTTLE_MS);
        }
        if !st.pending.is_empty() {
            next = now;
        }
        next
    }

    async fn tick(&self) {
        let pending = std::mem::take(&mut self.st().pending);
        self.exec(pending).await;
        let now = self.now();
        let due = self.st().cards.needs_presence(now);
        if !due.is_empty() {
            let needs_app = self.st().cards.needs_app(now);
            let app_covers = needs_app && self.app_covers(now).await;
            let quiet_until = self.quiet_until(now).await;
            let mut present_set = BTreeSet::new();
            if quiet_until.is_none() && self.settings.presence {
                let idle = self.host.presence().await.ok().and_then(|p| p.idle_secs);
                for sid in &due {
                    let p = self.peek(sid).await;
                    if present(idle, &p, wall_ms()) {
                        present_set.insert(sid.clone());
                    }
                }
            }
            let effects = self.st().cards.tick(
                self.now(),
                &Inputs {
                    present: present_set,
                    quiet_until,
                    app_covers,
                },
            );
            self.exec(effects).await;
        } else {
            let effects = self.st().cards.tick(now, &Inputs::default());
            self.exec(effects).await;
        }
        self.tick_watches().await;
        self.tick_home().await;
        if self.now() >= self.st().next_check {
            self.st().next_check = self.now() + self.settings.self_check.as_millis() as u64;
            self.self_check().await;
        }
    }

    /// Whether the fleet pushes `needs_input` to one of the owner's devices, so a due card is
    /// left to the app (`defer_to_app`). Cached for a minute; `false` when the host can't tell.
    async fn app_covers(&self, now: u64) -> bool {
        if !self.settings.defer_to_app {
            return false;
        }
        let cached = self.st().push.get(now);
        let reading = match cached {
            Some(r) => r,
            None => {
                let r =
                    match tokio::time::timeout(defer::ASK_TIMEOUT, self.host.push_status()).await {
                        Ok(Ok(r)) => Some(r),
                        Ok(Err(e)) => {
                            self.log("debug", &format!("host.push: {e}"));
                            None
                        }
                        Err(_) => {
                            self.log("debug", "host.push: no answer");
                            None
                        }
                    };
                self.st().push.put(now, r.clone());
                r
            }
        };
        let covers = defer::covers(reading.as_ref(), defer::NEEDS_INPUT);
        let changed = self.st().deferring.replace(covers) != Some(covers);
        if changed {
            self.log(
                "info",
                if !covers {
                    "no app push reaches a device: cards post as usual"
                } else if self.settings.escalate_after.is_some() {
                    "the pooltime app gets needs-input pushes: cards wait for escalation"
                } else {
                    "the pooltime app gets needs-input pushes: no cards while it does"
                },
            );
        }
        covers
    }

    /// The end of the quiet hours `now` falls in (ms), if any.
    async fn quiet_until(&self, now: u64) -> Option<u64> {
        let t = now as f64 / 1000.0;
        let dnd = if self.settings.quiet == QuietSetting::Slack {
            Some(self.slack_dnd(now, false).await)
        } else {
            None
        };
        quiet::quiet_until(self.settings.quiet, t, quiet::local_clock(t), dnd.as_ref())
            .map(|end| (end * 1000.0) as u64)
    }

    /// The owner's Do Not Disturb windows (cached for 10 min).
    async fn slack_dnd(&self, now: u64, fresh: bool) -> DndReading {
        if let Some((at, w)) = self.st().dnd.clone() {
            if !fresh && now.saturating_sub(at) < (quiet::DND_CACHE_SECS * 1000.0) as u64 {
                return w;
            }
        }
        let token = self.user_token.as_deref().unwrap_or(&self.bot);
        let res = self
            .api
            .call_form("dnd.info", token, &[("user", &self.owner)])
            .await
            .map(|r| quiet::dnd_windows(&r, now as f64 / 1000.0))
            .map_err(|e| e.to_string());
        let was_ok = self.st().dnd.as_ref().is_none_or(|(_, w)| w.is_ok());
        if let (Err(e), true) = (&res, was_ok) {
            self.log(
                "warn",
                &format!(
                    "can't read Slack Do Not Disturb ({e}); quiet hours fall back to 22:00-08:00"
                ),
            );
        }
        self.st().dnd = Some((now, res.clone()));
        res
    }

    // --- watch --------------------------------------------------------------------------

    async fn start_watch(&self, sid: &str) {
        let old = self.st().watches.remove(sid);
        if let Some(old) = old {
            let _ = self
                .bot("chat.delete", json!({"channel": old.channel, "ts": old.ts}))
                .await;
        }
        let Some(sess) = self.session(sid) else {
            return;
        };
        let peek = self.peek(sid).await;
        let now = self.now();
        let until = now + WATCH_MS;
        let (blocks, text) = blocks::watch(&sess, &peek, &self.watch_footer(now), true);
        let ch = match self.channel().await {
            Ok(c) => c,
            Err(e) => return self.log("warn", &format!("watch: {e}")),
        };
        match self
            .bot(
                "chat.postMessage",
                json!({"channel": ch, "text": text, "blocks": blocks, "unfurl_links": false}),
            )
            .await
        {
            Ok(res) => {
                let ts = s(&res, "ts").unwrap_or_default();
                let rec = WatchRec {
                    channel: ch,
                    ts: ts.clone(),
                    until,
                    last_key: watch_key(&blocks),
                    last_edit: now,
                };
                let _ = self
                    .host
                    .kv_set(
                        &format!("watch/{sid}"),
                        serde_json::to_value(&rec).unwrap_or_default(),
                    )
                    .await;
                // Two Watch clicks race: the message that lost is deleted, not orphaned.
                let lost = {
                    let mut st = self.st();
                    st.threads.insert(ts, sid.to_string());
                    let lost = st.watches.insert(sid.to_string(), rec);
                    if let Some(l) = &lost {
                        st.threads.remove(&l.ts);
                    }
                    lost
                };
                if let Some(l) = lost {
                    let _ = self
                        .bot("chat.delete", json!({"channel": l.channel, "ts": l.ts}))
                        .await;
                }
                self.wake.notify_one();
                self.log("info", &format!("watching {sid}"));
            }
            Err(e) => self.log("warn", &format!("watch post: {e}")),
        }
    }

    fn watch_footer(&self, now: u64) -> String {
        format!("Live · updated {}", quiet::local_hhmm(now as f64 / 1000.0))
    }

    async fn end_watch(&self, sid: &str) {
        let w = {
            let mut st = self.st();
            let w = st.watches.remove(sid);
            if let Some(w) = &w {
                st.threads.remove(&w.ts);
            }
            w
        };
        if let Some(w) = w {
            let _ = self
                .bot("chat.delete", json!({"channel": w.channel, "ts": w.ts}))
                .await;
            let _ = self.host.kv_delete(&format!("watch/{sid}")).await;
            self.log("info", &format!("watch ended for {sid}"));
        }
    }

    async fn tick_watches(&self) {
        let now = self.now();
        let due: Vec<(String, WatchRec)> = self
            .st()
            .watches
            .iter()
            .filter(|(_, w)| now >= w.until || now >= w.last_edit + WATCH_THROTTLE_MS)
            .map(|(k, w)| (k.clone(), w.clone()))
            .collect();
        for (sid, w) in due {
            let sess = self.session(&sid);
            let live = now < w.until && sess.as_ref().is_some_and(|s| !s.finished());
            let Some(sess) = sess.filter(|_| live) else {
                self.end_watch(&sid).await;
                continue;
            };
            let peek = self.peek(&sid).await;
            let (blocks, text) = blocks::watch(&sess, &peek, &self.watch_footer(now), true);
            let key = watch_key(&blocks);
            if key != w.last_key {
                if let Err(e) = self
                    .bot(
                        "chat.update",
                        json!({"channel": w.channel, "ts": w.ts, "text": text, "blocks": blocks}),
                    )
                    .await
                {
                    self.log("warn", &format!("watch update for {sid}: {e}"));
                }
            }
            if let Some(w) = self.st().watches.get_mut(&sid) {
                w.last_key = key;
                w.last_edit = now;
            }
        }
    }

    // --- Home tab -----------------------------------------------------------------------

    fn home_sigs(&self) -> (String, String) {
        let st = self.st();
        let states: String = st
            .sessions
            .values()
            .map(|s| format!("{}:{}:{};", s.session_id, s.state, s.name))
            .collect();
        let detail: String = st
            .sessions
            .values()
            .map(|s| {
                format!(
                    "{}={}|{};",
                    s.session_id,
                    s.needs.as_deref().unwrap_or(""),
                    s.detail.as_deref().unwrap_or("")
                )
            })
            .collect();
        (states.clone(), format!("{states}#{detail}"))
    }

    async fn tick_home(&self) {
        let (seen, dirty, published, old_states, old_sig) = {
            let st = self.st();
            (
                st.saved.home_seen,
                st.home_dirty,
                st.home_published,
                st.home_states.clone(),
                st.home_sig.clone(),
            )
        };
        if !seen || !dirty {
            return;
        }
        let (states, sig) = self.home_sigs();
        if sig == old_sig {
            self.st().home_dirty = false;
            return;
        }
        if states == old_states && self.now() < published + HOME_THROTTLE_MS {
            return;
        }
        self.publish_home().await;
    }

    async fn publish_home(&self) {
        let (states, sig) = self.home_sigs();
        let sessions: Vec<Session> = {
            let mut st = self.st();
            st.home_dirty = false;
            st.home_states = states;
            st.home_sig = sig;
            st.home_published = self.now();
            st.sessions.values().cloned().collect()
        };
        let view = blocks::home(&sessions, &quiet::local_hhmm(self.now() as f64 / 1000.0));
        if let Err(e) = self
            .bot(
                "views.publish",
                json!({"user_id": self.owner, "view": view}),
            )
            .await
        {
            self.log("warn", &format!("home: {e}"));
        }
    }

    // --- self-check ---------------------------------------------------------------------

    async fn self_check(&self) {
        let retry = std::mem::take(&mut self.st().saved.undeleted);
        let mut left = Vec::new();
        for u in retry {
            if !self.delete_item(&u).await {
                left.push(u);
            }
        }
        self.st().saved.undeleted = left;

        let mut problems = Vec::new();
        let mut slack_down = false;
        if let Err(e) = self.bot("auth.test", json!({})).await {
            if e.is_transport() {
                slack_down = true;
                problems.push(format!("Slack is unreachable ({e})."));
            } else if e.code().is_some() {
                // Not when it only says to ask less often.
                problems.push(format!(
                    "Slack rejected the bot token ({e}); reinstall the app and update the `bot_token` secret."
                ));
            }
        }
        if let Some(t) = &self.user_token {
            if let Err(e) = self.api.call("auth.test", t, &json!({})).await {
                if e.code().is_some() {
                    problems.push(format!(
                        "Slack rejected your user token ({e}), so your thread replies won't be cleaned up; update the `user_token` secret."
                    ));
                }
            }
        }
        let down = self.socket.down_for();
        if self.has_app_token && down > SOCKET_GRACE {
            problems.push(format!(
                "Buttons and thread replies aren't reaching Claude Jobs: Socket Mode has been down for {} min.",
                down.as_secs() / 60
            ));
        }
        let source = self.st().source.clone();
        if !source.0 {
            problems.push(format!(
                "pooltime can't see your sessions right now ({}); cards may be missing.",
                source.1.as_deref().unwrap_or("source down")
            ));
        }
        if self.settings.quiet == QuietSetting::Slack {
            if let Err(e) = self.slack_dnd(self.now(), true).await {
                if !e.contains("unreachable") {
                    problems.push(format!(
                        "Can't read your Slack Do Not Disturb ({e}), so quiet hours are 22:00-08:00. Add the `dnd:read` scope from the app manifest and reinstall."
                    ));
                }
            }
        }
        let old = self.st().saved.health_ts.clone();
        if problems.is_empty() {
            if let Some(ts) = old {
                if let Ok(ch) = self.channel().await {
                    let _ = self
                        .bot("chat.delete", json!({"channel": ch, "ts": ts}))
                        .await;
                }
                self.st().saved.health_ts = None;
                self.log("info", "self-check ok again; cleared the problem message");
            }
            self.save().await;
            return;
        }
        self.log("warn", &format!("self-check: {}", problems.join(" | ")));
        if slack_down {
            self.save().await;
            return;
        }
        let Ok(ch) = self.channel().await else { return };
        if let Some(ts) = old {
            let _ = self
                .bot("chat.delete", json!({"channel": ch, "ts": ts}))
                .await;
        }
        let ts = self
            .bot(
                "chat.postMessage",
                json!({"channel": ch, "text": blocks::health_text(&problems)}),
            )
            .await
            .ok()
            .and_then(|r| s(&r, "ts"));
        self.st().saved.health_ts = ts;
        self.save().await;
    }

    // --- Slack → sessions ---------------------------------------------------------------

    /// The ack payload for an envelope (Answer… validation errors), synchronously.
    pub fn ack_payload(&self, kind: &str, p: &Value) -> Option<Value> {
        if kind != "interactive"
            || owner_of(kind, p).as_deref() != Some(self.owner.as_str())
            || s(p, "type").as_deref() != Some("view_submission")
            || ptr(p, "/view/callback_id").as_deref() != Some("answer_modal")
        {
            return None;
        }
        let meta: Value = ptr(p, "/view/private_metadata")
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or(Value::Null);
        let key = format!(
            "{}:{}",
            s(&meta, "s").unwrap_or_default(),
            s(&meta, "t").unwrap_or_default()
        );
        let qs = self.st().modal_questions.get(&key).cloned()?;
        match blocks::compose_answers(&qs, p.pointer("/view/state/values").unwrap_or(&Value::Null))
        {
            Ok(_) => None,
            Err(errors) => Some(json!({"response_action": "errors", "errors": errors})),
        }
    }

    pub async fn handle(self: Arc<Self>, env: Envelope) {
        let p = &env.payload;
        match env.kind.as_str() {
            "interactive" => {
                if owner_of(&env.kind, p).as_deref() != Some(self.owner.as_str()) {
                    return;
                }
                match (
                    s(p, "type").as_deref(),
                    ptr(p, "/view/callback_id").as_deref(),
                ) {
                    (Some("block_actions"), _) => self.on_action(p).await,
                    (Some("view_submission"), Some("answer_modal")) => {
                        self.on_answer_modal(p).await
                    }
                    (Some("view_submission"), Some("reply_modal")) => {
                        let sid = ptr(p, "/view/private_metadata").unwrap_or_default();
                        let text =
                            ptr(p, "/view/state/values/reply/text/value").unwrap_or_default();
                        if !text.trim().is_empty() {
                            self.deliver(&sid, &text, None).await;
                        }
                    }
                    (Some("view_submission"), Some("launch_modal")) => self.on_launch(p).await,
                    // Cancelled: forget the questions cached for its validation.
                    (Some("view_closed"), Some("answer_modal")) => {
                        let meta: Value = ptr(p, "/view/private_metadata")
                            .and_then(|m| serde_json::from_str(&m).ok())
                            .unwrap_or(Value::Null);
                        let key = format!(
                            "{}:{}",
                            s(&meta, "s").unwrap_or_default(),
                            s(&meta, "t").unwrap_or_default()
                        );
                        self.st().modal_questions.remove(&key);
                    }
                    _ => {}
                }
            }
            "events_api" => {
                let Some(ev) = p.get("event") else { return };
                if s(ev, "user").as_deref() != Some(self.owner.as_str()) {
                    return;
                }
                match s(ev, "type").as_deref() {
                    Some("app_home_opened") => {
                        if s(ev, "tab").as_deref().is_some_and(|t| t != "home") {
                            return;
                        }
                        self.st().saved.home_seen = true;
                        self.save().await;
                        self.publish_home().await;
                    }
                    Some("message")
                        if s(ev, "channel_type").as_deref() == Some("im")
                            && ev.get("bot_id").is_none()
                            && matches!(
                                s(ev, "subtype").as_deref(),
                                // A reply with a file, and one also sent to the channel.
                                None | Some("file_share" | "thread_broadcast")
                            ) =>
                    {
                        self.on_dm(ev).await
                    }
                    _ => {}
                }
            }
            _ => {}
        }
    }

    async fn on_dm(&self, ev: &Value) {
        let ch = s(ev, "channel").unwrap_or_default();
        let ts = s(ev, "ts").unwrap_or_default();
        let text = mrkdwn::unescape(&s(ev, "text").unwrap_or_default());
        let Some(thread_ts) = s(ev, "thread_ts") else {
            let _ = self.bot("chat.postMessage", json!({"channel": ch, "thread_ts": ts,
                "text": "Reply inside a job's thread, use *Reply…* on its card, or *Start a job…* on the Home tab."})).await;
            return;
        };
        let sid = {
            let mut st = self.st();
            let sid = st.threads.get(&thread_ts).cloned();
            if let Some(r) = sid.as_ref().and_then(|s| st.recs.get_mut(s)) {
                r.yours.push(ts.clone());
            }
            sid
        };
        match sid {
            // Its job gets only the text.
            Some(sid) => {
                self.save_card(&sid).await;
                let alone = text.trim().is_empty();
                if !alone {
                    self.deliver(&sid, &text, Some((&ch, &ts))).await;
                }
                let files = ev["files"].as_array().is_some_and(|f| !f.is_empty());
                if alone || files {
                    let note = if alone {
                        "Files don't reach the job, only text: write your reply as a message."
                    } else {
                        "Files don't reach the job: it got only your text."
                    };
                    let _ = self
                        .bot(
                            "chat.postMessage",
                            json!({"channel": ch, "thread_ts": thread_ts, "text": note}),
                        )
                        .await;
                }
            }
            None => {
                let _ = self
                    .bot(
                        "chat.postMessage",
                        json!({"channel": ch, "thread_ts": thread_ts,
                    "text": "I don't know which job this thread belongs to."}),
                    )
                    .await;
            }
        }
    }

    /// Send `text` to the session as the owner's next message. `user_msg` = the owner's own
    /// Slack message (thread reply), which gets a ✅ when there's no card to delete.
    async fn deliver(&self, sid: &str, text: &str, user_msg: Option<(&str, &str)>) {
        match self.host.reply(sid, text).await {
            Ok(r) => {
                self.log(
                    "info",
                    &format!("delivered to {sid} on {}: {}", r.machine, cut(text, 200)),
                );
                let (had, effects) = {
                    let mut st = self.st();
                    let had = st.recs.contains_key(sid);
                    (had, st.cards.answered(sid))
                };
                if had {
                    self.exec(effects).await;
                } else if let Some((ch, ts)) = user_msg {
                    let _ = self
                        .bot(
                            "reactions.add",
                            json!({"channel": ch, "timestamp": ts, "name": "white_check_mark"}),
                        )
                        .await;
                }
            }
            Err(e) => {
                self.log("warn", &format!("deliver to {sid}: {e}"));
                let (job, machine) = self
                    .session(sid)
                    .map(|s| (s.job_id, s.machine))
                    .unwrap_or_default();
                self.note(
                    sid,
                    &format!(
                        ":warning: Couldn't send to the job: {}. Open it with `claude attach {job}` on `{machine}`.",
                        esc(&e.to_string())
                    ),
                )
                .await;
            }
        }
    }

    /// The session's open question, if it is still `tid`.
    async fn live_question(&self, sid: &str, tid: &str) -> Result<Vec<Question>, &'static str> {
        if self.session(sid).is_none() {
            return Err("That job isn't running any more.");
        }
        match self.peek(sid).await.question {
            Some(q) if q.tool_use_id == tid => Ok(q.questions),
            _ => Err("That question was already answered."),
        }
    }

    /// A stale click: say why and bring the card up to date.
    async fn stale(&self, sid: &str, why: &str) {
        self.note(sid, why).await;
        if let Some(sess) = self.session(sid) {
            self.upsert(sess, None, true).await;
        }
    }

    async fn open_loading(&self, trigger: &str, title: &str) -> Option<String> {
        match self
            .bot(
                "views.open",
                json!({"trigger_id": trigger, "view": blocks::loading_modal(title)}),
            )
            .await
        {
            Ok(r) => ptr(&r, "/view/id"),
            Err(e) => {
                self.log("warn", &format!("views.open: {e}"));
                None
            }
        }
    }

    async fn update_view(&self, view_id: &str, view: Value) {
        if let Err(e) = self
            .bot("views.update", json!({"view_id": view_id, "view": view}))
            .await
        {
            self.log("warn", &format!("views.update: {e}"));
        }
    }

    fn push(&self, effects: Vec<Effect>) {
        if !effects.is_empty() {
            self.st().pending.extend(effects);
            self.wake.notify_one();
        }
    }

    async fn on_action(&self, p: &Value) {
        let Some(action) = p.pointer("/actions/0") else {
            return;
        };
        let action_id = s(action, "action_id").unwrap_or_default();
        let v: Value = s(action, "value")
            .and_then(|x| serde_json::from_str(&x).ok())
            .unwrap_or(Value::Null);
        let sid = s(&v, "s").unwrap_or_default();
        let tid = s(&v, "t").unwrap_or_default();

        if let Some(oi) = action_id
            .strip_prefix("answer_")
            .and_then(|n| n.parse::<usize>().ok())
        {
            match self.live_question(&sid, &tid).await {
                Ok(qs) => {
                    let label = qs
                        .first()
                        .and_then(|q| q.options.get(oi))
                        .map(|o| o.label.clone())
                        .unwrap_or_default();
                    self.deliver(&sid, &label, None).await;
                }
                Err(why) => self.stale(&sid, why).await,
            }
            return;
        }
        match action_id.as_str() {
            "reply" => {
                let Some(trigger) = s(p, "trigger_id") else {
                    return;
                };
                // D14: open at once, fill in once the peek is back.
                let Some(view_id) = self.open_loading(&trigger, "Claude job").await else {
                    return;
                };
                let Some(sess) = self.session(&sid) else {
                    self.update_view(
                        &view_id,
                        blocks::notice_modal("Claude job", "That job isn't running any more."),
                    )
                    .await;
                    let effects = self.st().cards.removed(&sid);
                    self.push(effects);
                    return;
                };
                let peek = self.peek(&sid).await;
                let view = match peek.question.as_ref().filter(|_| sess.waiting()) {
                    Some(q) => {
                        self.st()
                            .modal_questions
                            .insert(format!("{sid}:{}", q.tool_use_id), q.questions.clone());
                        blocks::answer_modal(&sess, q)
                    }
                    None => blocks::reply_modal(&sess),
                };
                self.update_view(&view_id, view).await;
            }
            "recommended" => match self.live_question(&sid, &tid).await {
                Ok(qs) => match blocks::recommended_answer(&qs) {
                    Some(a) => self.deliver(&sid, &a, None).await,
                    None => {
                        self.note(
                            &sid,
                            "Not every question has a recommended option; use *Answer…*.",
                        )
                        .await
                    }
                },
                Err(why) => self.stale(&sid, why).await,
            },
            "suggest" => {
                let text = s(&v, "a").unwrap_or_default();
                if !text.is_empty() {
                    self.deliver(&sid, &text, None).await;
                }
            }
            "stop" => {
                match self.host.stop(&sid).await {
                    Ok(r) => self.log("info", &format!("stopped {sid} on {}", r.machine)),
                    Err(e) => {
                        self.note(
                            &sid,
                            &format!(":warning: Couldn't stop the job: {}", esc(&e.to_string())),
                        )
                        .await;
                        return;
                    }
                }
                let effects = self.st().cards.settle(&sid);
                self.push(effects);
            }
            "dismiss" => {
                self.log("info", &format!("dismissed {sid}"));
                let effects = self.st().cards.dismissed(&sid);
                self.push(effects);
            }
            "watch" => self.start_watch(&sid).await,
            "unwatch" => {
                if let Some(w) = self.st().watches.get_mut(&sid) {
                    w.until = 0;
                }
                self.wake.notify_one();
            }
            "launch" => {
                let Some(trigger) = s(p, "trigger_id") else {
                    return;
                };
                let Some(view_id) = self.open_loading(&trigger, "Start a Claude job").await else {
                    return;
                };
                let repos = match self.host.repos().await {
                    Ok(r) => r,
                    Err(e) => {
                        self.update_view(
                            &view_id,
                            blocks::notice_modal(
                                "Start a Claude job",
                                &format!("Couldn't list your repos: {}", esc(&e.to_string())),
                            ),
                        )
                        .await;
                        return;
                    }
                };
                let ch = self.channel().await.unwrap_or_default();
                self.update_view(
                    &view_id,
                    blocks::launch_modal(&repos, &self.settings.models, &ch),
                )
                .await;
            }
            _ => {}
        }
    }

    async fn on_answer_modal(&self, p: &Value) {
        let meta: Value = ptr(p, "/view/private_metadata")
            .and_then(|m| serde_json::from_str(&m).ok())
            .unwrap_or(Value::Null);
        let sid = s(&meta, "s").unwrap_or_default();
        let tid = s(&meta, "t").unwrap_or_default();
        let values = p.pointer("/view/state/values").unwrap_or(&Value::Null);
        let key = format!("{sid}:{tid}");
        // The ack already showed the errors and the modal stays open: nothing to do yet, and the
        // questions stay cached for the corrected submit.
        let cached = self.st().modal_questions.get(&key).cloned();
        if cached.is_some_and(|qs| blocks::compose_answers(&qs, values).is_err()) {
            return;
        }
        self.st().modal_questions.remove(&key);
        let qs = match self.live_question(&sid, &tid).await {
            Ok(qs) => qs,
            Err(why) => return self.stale(&sid, why).await,
        };
        match blocks::compose_answers(&qs, values) {
            Ok(text) => self.deliver(&sid, &text, None).await,
            Err(_) => {
                self.note(&sid, "Every question needs an answer; use *Answer…* again.")
                    .await
            }
        }
    }

    async fn on_launch(&self, p: &Value) {
        let v = |b: &str| {
            p.pointer(&format!("/view/state/values/{b}/v"))
                .cloned()
                .unwrap_or(Value::Null)
        };
        let prompt = s(&v("prompt"), "value").unwrap_or_default();
        let picked = ptr(&v("repo"), "/selected_option/value").unwrap_or_default();
        let model = ptr(&v("model"), "/selected_option/value");
        let name = s(&v("name"), "value");
        let Some((machine, repo)) = blocks::parse_repo_value(&picked) else {
            return;
        };
        if prompt.trim().is_empty() {
            return;
        }
        let origin = ptr(p, "/view/private_metadata").unwrap_or_default();
        let params = StartParams {
            prompt: prompt.clone(),
            repo: repo.clone(),
            machine,
            name: name.clone(),
            model: model.clone(),
        };
        match self.host.start(&params).await {
            Ok(r) => {
                let label = name.unwrap_or_else(|| cut(&prompt, 60));
                self.log("info", &format!("started a job in {repo} on {}", r.machine));
                let text = format!(
                    ":rocket: Started *{}* in {} on `{}` ({}) · watch it from the Home tab",
                    esc(&label),
                    esc(&repo),
                    esc(&r.machine),
                    esc(model.as_deref().unwrap_or("default model"))
                );
                if let Err(e) = self
                    .bot(
                        "chat.postEphemeral",
                        json!({"channel": origin, "user": self.owner, "text": text}),
                    )
                    .await
                {
                    self.log("warn", &format!("launch confirmation: {e}"));
                }
            }
            Err(e) => {
                self.log("warn", &format!("start in {repo}: {e}"));
                if let Ok(ch) = self.channel().await {
                    let _ = self.bot("chat.postMessage", json!({"channel": ch,
                        "text": format!(":warning: Couldn't start a job in {}: {}", esc(&repo), esc(&e.to_string()))})).await;
                }
            }
        }
    }

    // --- startup ------------------------------------------------------------------------

    /// Restore cards from the KV store: keep those whose session still waits, delete the rest.
    async fn restore(&self) {
        if let Ok(Some(saved)) = self.host.kv_get("state").await {
            if let Ok(s) = serde_json::from_value::<Saved>(saved) {
                self.st().saved = s;
            }
        }
        for key in self.host.kv_list(Some("watch/")).await.unwrap_or_default() {
            if let Ok(Some(v)) = self.host.kv_get(&key).await {
                if let Ok(w) = serde_json::from_value::<WatchRec>(v) {
                    let _ = self
                        .bot("chat.delete", json!({"channel": w.channel, "ts": w.ts}))
                        .await;
                }
            }
            let _ = self.host.kv_delete(&key).await;
        }
        for key in self.host.kv_list(Some("card/")).await.unwrap_or_default() {
            let sid = key.trim_start_matches("card/").to_string();
            let rec = match self.host.kv_get(&key).await {
                Ok(Some(v)) => serde_json::from_value::<CardRec>(v).ok(),
                _ => None,
            };
            let Some(rec) = rec else {
                let _ = self.host.kv_delete(&key).await;
                continue;
            };
            let waiting = self.session(&sid).is_some_and(|s| s.waiting());
            {
                let mut st = self.st();
                st.threads.insert(rec.ts.clone(), sid.clone());
                st.recs.insert(sid.clone(), rec.clone());
                if waiting {
                    st.cards
                        .restore(&sid, &rec.sig, rec.posted_at, rec.remind_at);
                }
            }
            if !waiting {
                self.log("info", &format!("deleting the stale card for {sid}"));
                self.delete_card(&sid).await;
            }
        }
    }
}

/// A watch message's content without its clock, to skip edits when only the time moved.
fn watch_key(blocks: &[Value]) -> String {
    blocks
        .iter()
        .filter(|b| b["type"] != "context")
        .map(Value::to_string)
        .collect()
}

/// Read the owner's Slack user id.
async fn resolve_owner(api: &Api, bot: &str, owner: &Owner) -> Result<String> {
    match owner {
        Owner::UserId(u) => Ok(u.clone()),
        Owner::Email(e) => {
            let r = api
                .call_form("users.lookupByEmail", bot, &[("email", e)])
                .await
                .map_err(|e| anyhow!("looking up user_email: {e}"))?;
            ptr(&r, "/user/id").ok_or_else(|| anyhow!("users.lookupByEmail: no user id"))
        }
    }
}

/// Run Claude Jobs until the host shuts the plugin down.
pub async fn run_with(mut plugin: Plugin, transport: Option<Arc<dyn Transport>>) -> Result<()> {
    let host = plugin.host.clone();
    let settings = match Settings::from_config(&plugin.init.config) {
        Ok(s) => s,
        Err(e) => {
            host.log("error", &format!("config: {e}"));
            return Err(e);
        }
    };
    let bot = host
        .secret("bot_token")
        .await
        .map_err(|e| anyhow!("secret bot_token: {e}"))?;
    let app_token = host.secret("app_token").await.ok();
    let user_token = host.secret("user_token").await.ok();
    let api = Api::new(&settings.slack_api_url)?;
    let owner = resolve_owner(&api, &bot, &settings.owner).await?;
    let baseline = host.subscribe(&["*"]).await.context("events.subscribe")?;

    let timing = Timing {
        grace_ms: settings.grace.as_millis() as u64,
        remind_after_ms: settings.remind_after.map(|d| d.as_millis() as u64),
        escalate_after_ms: settings.escalate_after.map(|d| d.as_millis() as u64),
    };
    let socket_status = Arc::new(socket::Status::new_down());
    let start = Instant::now();
    let epoch_ms = wall_ms();
    let app = Arc::new(App {
        host: host.clone(),
        api: api.clone(),
        bot,
        user_token,
        has_app_token: app_token.is_some() || transport.is_some(),
        settings,
        owner,
        epoch_ms,
        start,
        state: Mutex::new(State {
            sessions: baseline
                .sessions
                .iter()
                .map(|s| (s.session_id.clone(), s.clone()))
                .collect(),
            peeks: HashMap::new(),
            cards: Machine::new(timing),
            recs: HashMap::new(),
            threads: HashMap::new(),
            watches: HashMap::new(),
            pending: Vec::new(),
            saved: Saved::default(),
            home_dirty: true,
            home_states: String::new(),
            home_sig: String::new(),
            home_published: 0,
            next_check: epoch_ms + FIRST_CHECK_MS,
            source: (true, None),
            dnd: None,
            no_uploads: false,
            modal_questions: HashMap::new(),
            push: PushCache::default(),
            deferring: None,
        }),
        wake: Notify::new(),
        socket: socket_status.clone(),
    });
    app.log(
        "info",
        &format!(
            "Claude Jobs started ({} sessions, grace {}s)",
            baseline.sessions.len(),
            app.settings.grace.as_secs()
        ),
    );
    app.restore().await;
    for sess in baseline.sessions.into_iter().filter(Session::waiting) {
        app.upsert(sess, None, true).await;
    }

    let (env_tx, mut env_rx) = mpsc::channel::<Envelope>(256);
    let transport: Option<Arc<dyn Transport>> = transport.or_else(|| {
        app_token.map(|t| {
            Arc::new(SlackTransport {
                api: api.clone(),
                app_token: t,
            }) as Arc<dyn Transport>
        })
    });
    let socket_task = match transport {
        Some(t) => {
            let a = app.clone();
            let hook: AckHook = Arc::new(move |kind, p| a.ack_payload(kind, p));
            let h = host.clone();
            let log: Logger = Arc::new(move |level, msg| h.log(level, msg));
            Some(tokio::spawn(socket::run(
                t,
                hook,
                env_tx,
                socket_status,
                log,
            )))
        }
        None => {
            app.log(
                "warn",
                "no app_token secret: buttons and thread replies from Slack are off",
            );
            drop(env_tx);
            None
        }
    };

    loop {
        let wait = app.next_deadline().saturating_sub(app.now());
        tokio::select! {
            ev = plugin.next_event() => match ev {
                Some(e) => app.on_event(e).await,
                None => break,
            },
            Some(env) = env_rx.recv() => {
                tokio::spawn(app.clone().handle(env));
            }
            _ = tokio::time::sleep(Duration::from_millis(wait)) => {}
            _ = app.wake.notified() => {}
        }
        app.tick().await;
    }
    if let Some(t) = socket_task {
        t.abort();
    }
    app.log("info", "Claude Jobs stopped");
    Ok(())
}

/// Messages remembered for a later delete retry, at most this many (the oldest go first).
const MAX_UNDELETED: usize = 500;

fn push_undeleted(list: &mut Vec<Undeleted>, more: Vec<Undeleted>) {
    list.extend(more);
    let over = list.len().saturating_sub(MAX_UNDELETED);
    list.drain(..over);
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_delete_retry_list_is_capped() {
        let item = |i: usize| Undeleted {
            kind: "bot".into(),
            channel: "D1".into(),
            id: i.to_string(),
        };
        let mut list = Vec::new();
        push_undeleted(&mut list, (0..MAX_UNDELETED + 10).map(item).collect());
        assert_eq!(list.len(), MAX_UNDELETED);
        assert_eq!(list[0].id, "10", "the oldest went first");
    }

    #[test]
    fn presence_follows_d13() {
        let now = 10_000_000;
        let typed = Peek {
            last_user_at: Some(now - 60_000),
            ..Peek::default()
        };
        let attached = Peek {
            attached: true,
            ..Peek::default()
        };
        let both = Peek {
            attached: true,
            last_user_at: Some(now - 60_000),
            ..Peek::default()
        };
        let old_typing = Peek {
            last_user_at: Some(now - 6 * 60_000),
            ..Peek::default()
        };
        assert!(present(Some(10), &typed, now));
        assert!(present(Some(10), &attached, now));
        assert!(!present(Some(10), &old_typing, now));
        assert!(!present(Some(200), &both, now), "away from the keyboard");
        // Unknown idle: attached and typed only.
        assert!(!present(None, &typed, now));
        assert!(!present(None, &attached, now));
        assert!(present(None, &both, now));
    }

    #[test]
    fn signature_changes_with_needs_question_and_text() {
        let sess = Session {
            needs: Some("pick".into()),
            ..Session::default()
        };
        let a = signature(&sess, None);
        let p = Peek {
            said: vec!["hello".into()],
            ..Peek::default()
        };
        let b = signature(&sess, Some(&p));
        assert_ne!(a, b);
        let mut sess2 = sess.clone();
        sess2.needs = Some("other".into());
        assert_ne!(signature(&sess2, Some(&p)), b);
        assert_eq!(signature(&sess, Some(&p)), b);
    }

    #[test]
    fn watch_key_ignores_the_clock() {
        let a = vec![
            json!({"type": "section"}),
            json!({"type": "context", "x": 1}),
        ];
        let b = vec![
            json!({"type": "section"}),
            json!({"type": "context", "x": 2}),
        ];
        assert_eq!(watch_key(&a), watch_key(&b));
    }
}
