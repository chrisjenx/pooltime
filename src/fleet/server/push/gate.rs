//! Pushes held while the owner is at a pooltime view ([`super::presence`]), and what of them is
//! still worth sending once they have been away for `idle_after`: each session that still needs
//! input (never dropped, only delayed), and each finish or move nobody saw at a view since.
//! A flag's push goes through here even when they are away, so that one past a device's limit
//! is sent later: a session that works on gets no reminder to make up for it. News a session's
//! agent has for its owner waits here for either reason, and always goes in the end: input at a
//! view doesn't say that it was seen there.

use std::collections::{HashMap, HashSet};
use std::time::{Duration, Instant};

use super::news_store::NewsStore;
use super::watch::{Transition, FORGET_AFTER};
use super::Notice;
use crate::config::PushEvent;

/// At most this many sessions' pushes are held; one that does not fit is sent at once instead.
pub const HELD_MAX: usize = 256;

/// One held push of a session.
#[derive(Clone, Debug)]
struct Item {
    /// Its `what` is a flag the owner has not been told of, also when a question came
    /// on top of it.
    transition: Transition,
    /// When it happened: a view's input after this means the owner saw it.
    at: Instant,
    /// The devices it has reached in a catch-up that the cap cut short.
    reached: HashSet<String>,
    /// Since when nobody can tell whether its wait goes on (its session is offline or missing):
    /// it is kept, unsent, and forgotten [`FORGET_AFTER`] after that.
    unknown_since: Option<Instant>,
}

/// Whether a held wait still waits on the owner.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Still {
    /// Yes: it goes at idle.
    Waits,
    /// Its session is offline or missing: kept (not sent) until it is back or for
    /// [`FORGET_AFTER`].
    Unknown,
    /// Answered: forgotten.
    Done,
}

/// A held move push ("Moved to", "Move stuck", "Move failed").
#[derive(Clone, Debug)]
struct Move {
    notice: Notice,
    at: Instant,
}

/// What a session's agent tells its owner once ([`super::news`]), or several such at once
/// ([`Held::news_for`]). No `Debug`: the message is never logged.
#[derive(Clone)]
pub struct News {
    pub session_id: String,
    /// What the session is called ([`Transition::name`]).
    pub name: String,
    pub profile_label: Option<String>,
    /// One line.
    pub message: String,
    /// Unix microseconds: when it, or the newest in it, was told.
    pub at: u64,
}

impl News {
    /// What [`News::at`] is now.
    pub fn now() -> u64 {
        let since = std::time::SystemTime::now().duration_since(std::time::UNIX_EPOCH);
        since.map_or(0, |d| d.as_micros() as u64)
    }
}

/// One thing told, until every device has it.
pub struct Message {
    pub text: String,
    /// [`News::at`]: no two of a session are the same.
    pub at: u64,
    /// The devices it reached.
    pub done: HashSet<String>,
}

/// The news of one session that waits, the oldest first.
pub struct Queue {
    pub name: String,
    pub profile_label: Option<String>,
    pub messages: Vec<Message>,
    /// It goes no earlier.
    pub not_before: Option<Instant>,
    /// While its session waits on the owner, whom a push told of that, it goes no earlier.
    pub behind_wait: Option<Instant>,
    /// The held wait that is for ([`Item::at`]).
    pub behind: Option<Instant>,
}

/// The most messages kept of a session: the oldest go first.
const QUEUE_MAX: usize = 100;

/// The longest text of several news in one push, in bytes: FCM takes 4 KB in all, and some
/// messages carry the text twice.
const NEWS_JOINED_MAX: usize = 1200;

/// News no device took is forgotten after this.
pub const NEWS_KEEP: Duration = Duration::from_secs(7 * 24 * 3600);

/// How long news lets the push of a wait of its session stand on the phone before it takes its
/// place. Less when the wait ends.
pub const BEHIND_WAIT: Duration = Duration::from_secs(600);

/// The pushes held back while the owner is active, at most one per session and kind (a newer one
/// replaces it, as it would replace it on the phone): a session's held wait and its held move
/// are kept apart, so a move never drops a needs-input that still waits. So is its news, which
/// goes after a wait's ([`Held::release_news`]), and which a newer one joins.
#[derive(Default)]
pub struct Held {
    items: HashMap<String, Item>,
    moves: HashMap<String, Move>,
    /// At most one per session, which bounds it: it takes no room from the others.
    news: HashMap<String, Queue>,
    /// Where the news is kept over a restart.
    store: Option<NewsStore>,
}

/// Whether a push of `event` tells of a wait (kept until the session stops waiting), rather than
/// of something that happened (dropped once the owner saw it).
fn waits(event: PushEvent) -> bool {
    matches!(event, PushEvent::NeedsInput | PushEvent::Reminder)
}

/// Several news as one text, `texts` being the newest first.
pub fn joined<'a>(texts: impl Iterator<Item = &'a str>) -> String {
    let mut out = String::new();
    let mut more = 0;
    for text in texts {
        if out.is_empty() {
            out.push_str(text);
        } else if more > 0 || out.len() + text.len() > NEWS_JOINED_MAX {
            more += 1;
        } else {
            out.push_str(" · ");
            out.push_str(text);
        }
    }
    if more > 0 {
        out.push_str(&format!(" · and {more} more"));
    }
    out
}

impl Held {
    /// Hold `t`, or give it back when the store is full (it is then sent at once).
    /// A flag raised on top of a held question goes with it.
    pub fn hold(&mut self, mut t: Transition, now: Instant) -> Option<Transition> {
        if self.len() >= HELD_MAX && !self.items.contains_key(&t.session_id) {
            return Some(t);
        }
        // A newer push replaces a held "Moved to" (old news); a stuck or failed move stays.
        if self
            .moves
            .get(&t.session_id)
            .is_some_and(|m| m.notice.event == "moved")
        {
            self.moves.remove(&t.session_id);
        }
        if let Some(i) = self.items.get_mut(&t.session_id) {
            if i.transition.asks && t.what.is_some() && !t.asks {
                i.transition.what = t.what;
                // A device the question reached has not heard of the flag.
                i.reached.clear();
                return None;
            }
        }
        let old = self.items.remove(&t.session_id);
        if t.what.is_none() && waits(t.event) {
            t.what = old.and_then(|i| i.transition.what);
        }
        self.items.insert(
            t.session_id.clone(),
            Item {
                transition: t,
                at: now,
                reached: HashSet::new(),
                unknown_since: None,
            },
        );
        None
    }

    /// Hold `t`, which was sent at once and reached only the devices `reached`, for the others.
    /// With a flag that waited already it is one push, which those are owed too.
    pub fn held_back(&mut self, t: Transition, reached: &[String], now: Instant) {
        let (id, what) = (t.session_id.clone(), t.what.clone());
        let flag = self.items.get(&id).filter(|i| i.transition.flag_alone());
        let had_flag = flag.map(|i| i.reached.clone()).unwrap_or_default();
        if self.hold(t, now).is_some() {
            return; // full: lost
        }
        if let Some(i) = self.items.get_mut(&id) {
            // One that got the question is owed more only of a flag it has not heard of.
            let all = i.transition.what == what;
            let has = |d: &&String| all || had_flag.contains(*d);
            i.reached.extend(reached.iter().filter(has).cloned());
        }
    }

    /// Session `session` asks anew: a held question is an old one. A flag with it stays.
    pub fn superseded(&mut self, session: &str) {
        let Some(i) = self.items.get_mut(session) else {
            return;
        };
        if !i.transition.asks {
            return;
        }
        if i.transition.what.is_some() {
            i.transition.asks = false;
        } else {
            self.items.remove(session);
        }
    }

    /// Hold the move push `n` (it has a session), or give it back when the store is full.
    pub fn hold_move(&mut self, n: Notice, now: Instant) -> Option<Notice> {
        let Some(id) = n.session.clone() else {
            return Some(n);
        };
        if self.len() >= HELD_MAX && !self.moves.contains_key(&id) {
            return Some(n);
        }
        // A held finish is replaced; a held wait is kept (it goes at idle if it still waits).
        if self
            .items
            .get(&id)
            .is_some_and(|i| !waits(i.transition.event))
        {
            self.items.remove(&id);
        }
        self.moves.insert(id, Move { notice: n, at: now });
        None
    }

    /// Keep the news in `store` from now on, and hold what it has.
    pub fn keep_news_in(&mut self, store: NewsStore) -> anyhow::Result<()> {
        self.news = store.load()?;
        self.store = Some(store);
        Ok(())
    }

    /// Hold `n` behind its session's older news.
    pub fn hold_news(&mut self, n: News) {
        let q = self
            .news
            .entry(n.session_id.clone())
            .or_insert_with(|| Queue {
                name: String::new(),
                profile_label: None,
                messages: Vec::new(),
                not_before: None,
                behind_wait: None,
                behind: None,
            });
        q.name = n.name;
        q.profile_label = n.profile_label;
        let at = q.messages.last().map_or(n.at, |m| n.at.max(m.at + 1));
        // The same again, and nobody has it yet: once is enough.
        let same = |m: &Message| m.done.is_empty() && m.text == n.message;
        let again: Vec<u64> = (q.messages.iter().filter(|m| same(m)).map(|m| m.at)).collect();
        q.messages.retain(|m| !again.contains(&m.at));
        q.messages.push(Message {
            text: n.message,
            at,
            done: HashSet::new(),
        });
        self.stored(|s| {
            s.delete(&n.session_id, &again)?;
            s.add(&n.session_id, &self.news[&n.session_id])
        });
        let all = &self.news[&n.session_id].messages;
        if all.len() > QUEUE_MAX {
            let first = all[all.len() - QUEUE_MAX].at;
            self.drop_news(&n.session_id, |m| m.at < first);
        }
    }

    /// What device `token` has not been told of `session` yet, as one, the newest first.
    pub fn news_for(&self, session: &str, token: &str) -> Option<News> {
        let q = self.news.get(session)?;
        let left = q.messages.iter().rev().filter(|m| !m.done.contains(token));
        let newest = left.clone().next()?;
        let message = joined(left.map(|m| m.text.as_str()));
        Some(News {
            session_id: session.to_owned(),
            name: q.name.clone(),
            profile_label: q.profile_label.clone(),
            message,
            at: newest.at,
        })
    }

    /// Device `token` got the news of `session` up to that of `at`.
    pub fn news_reached(&mut self, session: &str, token: &str, at: u64) {
        let Some(q) = self.news.get_mut(session) else {
            return;
        };
        let mut got = Vec::new();
        for m in q.messages.iter_mut().filter(|m| m.at <= at) {
            if m.done.insert(token.to_owned()) {
                got.push(m.at);
            }
        }
        if let Some(q) = self.news.get(session) {
            let got = q.messages.iter().filter(|m| got.contains(&m.at));
            self.stored(|s| s.set_done(session, got));
        }
    }

    /// Forget the news of `session` that each of `devices` has. Without any, it waits for one.
    pub fn settle_news(&mut self, session: &str, devices: &[&str]) {
        if !devices.is_empty() {
            self.drop_news(session, |m| devices.iter().all(|d| m.done.contains(*d)));
        }
    }

    /// The owner saw the news of `session` up to that of `at`: no device needs it any more.
    pub fn news_seen(&mut self, session: &str, at: u64) {
        self.drop_news(session, |m| m.at <= at);
    }

    /// Forget the news of sessions that may tell none any more.
    pub fn retain_news(&mut self, may_tell: impl Fn(&str) -> bool) {
        let ids: Vec<String> = (self.news.keys().filter(|id| !may_tell(id)))
            .cloned()
            .collect();
        for id in ids {
            self.drop_news(&id, |_| true);
        }
    }

    fn drop_news(&mut self, session: &str, goes: impl Fn(&Message) -> bool) {
        let Some(q) = self.news.get_mut(session) else {
            return;
        };
        let gone: Vec<u64> = (q.messages.iter().filter(|m| goes(m)).map(|m| m.at)).collect();
        q.messages.retain(|m| !gone.contains(&m.at));
        if q.messages.is_empty() {
            self.news.remove(session);
        }
        if !gone.is_empty() {
            self.stored(|s| s.delete(session, &gone));
        }
    }

    /// The owner is told of a wait of `session` at `now`: its older news doesn't cover that.
    pub fn news_behind_wait(&mut self, session: &str, now: Instant) {
        if let Some(q) = self.news.get_mut(session) {
            q.behind_wait = Some(now + BEHIND_WAIT);
        }
    }

    fn stored(&self, f: impl FnOnce(&NewsStore) -> anyhow::Result<()>) {
        if let Some(Err(e)) = self.store.as_ref().map(f) {
            tracing::warn!("news won't outlast a restart: {e:#}");
        }
    }

    pub fn has_news(&self, session: &str) -> bool {
        self.news.contains_key(session)
    }

    /// How many are held, but for news.
    pub fn len(&self) -> usize {
        self.items.len() + self.moves.len()
    }

    /// Whether nothing is held, news included.
    pub fn is_empty(&self) -> bool {
        self.len() == 0 && self.news.is_empty()
    }

    /// The held pushes still worth sending now that the owner is away, in the order they happened;
    /// what is no longer is forgotten. A wait goes while `still` (which
    /// may bring the push up to date) says it [`Still::Waits`], is
    /// kept unsent while that is [`Still::Unknown`] (for at most [`FORGET_AFTER`]); a finish while
    /// its session `still_finished` (it did not start a new turn) and no view saw input after it
    /// (`seen_after`). What it returns stays held until [`Held::sent`] (a catch-up the cap cut
    /// short is retried).
    pub fn release(
        &mut self,
        now: Instant,
        still: impl Fn(&mut Transition) -> Still,
        still_finished: impl Fn(&str) -> bool,
        seen_after: impl Fn(Instant) -> bool,
    ) -> Vec<Transition> {
        self.items.retain(|id, item| {
            if !waits(item.transition.event) {
                return still_finished(id) && !seen_after(item.at);
            }
            match still(&mut item.transition) {
                Still::Waits => {
                    item.unknown_since = None;
                    true
                }
                Still::Done => false,
                Still::Unknown => {
                    let since = *item.unknown_since.get_or_insert(now);
                    now.saturating_duration_since(since) < FORGET_AFTER
                }
            }
        });
        let mut due: Vec<&Item> = self
            .items
            .values()
            .filter(|i| i.unknown_since.is_none())
            .collect();
        due.sort_by_key(|i| i.at);
        due.into_iter().map(|i| i.transition.clone()).collect()
    }

    /// The held move pushes to send now (and forgotten here): "Moved to" only when no view saw
    /// input after it; a stuck or failed move always.
    pub fn release_moves(&mut self, seen_after: impl Fn(Instant) -> bool) -> Vec<Notice> {
        let mut out: Vec<Move> = self
            .moves
            .drain()
            .map(|(_, m)| m)
            .filter(|m| m.notice.event != "moved" || !seen_after(m.at))
            .collect();
        out.sort_by_key(|m| m.at);
        out.into_iter().map(|m| m.notice).collect()
    }

    /// The sessions whose held news goes now, in the order it was told. That of a session whose wait
    /// is held stays (after [`Held::release`]: that goes first, unless nobody knows whether it still
    /// waits), and for [`BEHIND_WAIT`] after that went, while the session `still_waits`. What nobody
    /// took for [`NEWS_KEEP`] is forgotten.
    pub fn due_news(&mut self, now: Instant, still_waits: impl Fn(&str) -> bool) -> Vec<String> {
        let old = News::now().saturating_sub(NEWS_KEEP.as_micros() as u64);
        for id in self.news.keys().cloned().collect::<Vec<_>>() {
            self.drop_news(&id, |m| m.at < old);
        }
        let mut out = Vec::new();
        for (id, q) in &mut self.news {
            let goes = |i: &Item| waits(i.transition.event) && i.unknown_since.is_none();
            // Once for each: one that a device can't get stays held, and must not keep the news back
            // longer.
            let held = self.items.get(id).filter(|i| goes(i)).map(|i| i.at);
            if held.is_some() && q.behind != held {
                q.behind = held;
                q.behind_wait = Some(now + BEHIND_WAIT);
            }
            let early = |t: Option<Instant>| t.is_some_and(|t| now < t);
            if !early(q.not_before) && !(early(q.behind_wait) && still_waits(id)) {
                out.push((q.messages[0].at, id.clone()));
            }
        }
        out.sort();
        out.into_iter().map(|(_, id)| id).collect()
    }

    /// Whether session `session`'s held push already reached device `token`.
    pub fn reached(&self, session: &str, token: &str) -> bool {
        self.items
            .get(session)
            .is_some_and(|i| i.reached.contains(token))
    }

    /// Session `session`'s held push reached device `token`.
    pub fn mark_reached(&mut self, session: &str, token: &str) {
        if let Some(i) = self.items.get_mut(session) {
            i.reached.insert(token.to_owned());
        }
    }

    /// Reminder `t` reached device `token`: a held push that tells of the same flag or question
    /// and nothing else need not go there any more.
    pub fn reminded(&mut self, t: &Transition, token: &str) {
        if let Some(i) = self.items.get_mut(&t.session_id) {
            let held = &i.transition;
            let flag = held.flag_alone() && held.what == t.what;
            let question = held.asks && held.what.is_none() && t.tells_of_question();
            if flag || question {
                i.reached.insert(token.to_owned());
            }
        }
    }

    /// Session `session`'s held push of `event` went to every device: no longer held.
    pub fn sent(&mut self, session: &str, event: PushEvent) {
        if self
            .items
            .get(session)
            .is_some_and(|i| i.transition.event == event)
        {
            self.items.remove(session);
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::time::Duration;

    fn t(id: &str, event: PushEvent) -> Transition {
        Transition {
            session_id: id.into(),
            name: "fix-login".into(),
            event,
            profile_label: None,
            what: None,
            asks: event == PushEvent::NeedsInput,
            says: None,
            failed: false,
        }
    }

    fn yes(_: &mut Transition) -> Still {
        Still::Waits
    }

    fn done(_: &mut Transition) -> Still {
        Still::Done
    }

    fn ids(v: &[Transition]) -> Vec<(&str, PushEvent)> {
        v.iter().map(|t| (t.session_id.as_str(), t.event)).collect()
    }

    #[test]
    fn active_holds_needs_input() {
        let mut h = Held::default();
        let t0 = Instant::now();
        assert!(h.hold(t("s1", PushEvent::NeedsInput), t0).is_none());
        assert_eq!(h.len(), 1);
        // Released while it still waits, and kept until sent (a catch-up may be cut short).
        let due = h.release(t0, yes, |_| false, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::NeedsInput)]);
        assert_eq!(h.len(), 1);
        h.sent("s1", PushEvent::NeedsInput);
        assert!(h.is_empty());
    }

    #[test]
    fn answered_while_active_sends_nothing() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        h.hold(t("s2", PushEvent::NeedsInput), t0);
        assert!(h.release(t0, done, |_| true, |_| false).is_empty());
        assert!(h.is_empty(), "forgotten once the session stops waiting");
    }

    #[test]
    fn idle_sends_what_still_waits() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("answered", PushEvent::NeedsInput), t0);
        h.hold(
            t("waits", PushEvent::NeedsInput),
            t0 + Duration::from_secs(1),
        );
        h.hold(t("too", PushEvent::NeedsInput), t0 + Duration::from_secs(2));
        // Input after them does not matter: a wait is sent while it waits.
        let due = h.release(
            t0,
            |t| {
                if t.session_id == "answered" {
                    Still::Done
                } else {
                    Still::Waits
                }
            },
            |_| false,
            |_| true,
        );
        assert_eq!(
            ids(&due),
            [
                ("waits", PushEvent::NeedsInput),
                ("too", PushEvent::NeedsInput)
            ]
        );
    }

    #[test]
    fn finished_seen_is_dropped() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::Finished), t0);
        assert!(h
            .release(t0, done, |_| true, |at| at <= t0 + Duration::from_secs(1))
            .is_empty());
        assert!(h.is_empty());
        // A new turn before idle: dropped too.
        h.hold(t("s1", PushEvent::Finished), t0);
        assert!(h.release(t0, done, |_| false, |_| false).is_empty());
        assert!(h.is_empty());
    }

    #[test]
    fn finished_unseen_is_sent() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::Finished), t0);
        let due = h.release(t0, done, |id| id == "s1", |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::Finished)]);
    }

    #[test]
    fn one_per_session_the_newest() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        h.hold(t("s1", PushEvent::Finished), t0);
        assert_eq!(h.len(), 1);
        let due = h.release(t0, yes, |_| true, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::Finished)]);
        // `sent` for an older event leaves a newer one held.
        h.sent("s1", PushEvent::NeedsInput);
        assert_eq!(h.len(), 1);
    }

    #[test]
    fn a_held_flag_is_kept_by_what_comes_on_top_of_it() {
        let flag = |id: &str, what: &str| Transition {
            what: Some(what.into()),
            asks: false,
            ..t(id, PushEvent::NeedsInput)
        };
        let t0 = Instant::now();
        let what = |h: &mut Held| -> Option<String> {
            let due = h.release(t0, yes, |_| true, |_| false);
            assert_eq!(due.len(), 1);
            due[0].what.clone()
        };
        let mut h = Held::default();
        h.hold(flag("s1", "Plug in your iPhone"), t0);
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        assert_eq!(what(&mut h).as_deref(), Some("Plug in your iPhone"));
        // A later flag takes its place.
        h.hold(flag("s1", "Add the API key"), t0);
        assert_eq!(what(&mut h).as_deref(), Some("Add the API key"));
        // Nor does the flag drop what was held before it: the question may outlast it.
        let mut h = Held::default();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        h.mark_reached("s1", "phone");
        h.hold(flag("s1", "Plug in your iPhone"), t0);
        assert!(!h.reached("s1", "phone"), "it has not heard of the flag");
        let due = h.release(t0, yes, |_| true, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::NeedsInput)]);
        assert!(due[0].asks);
        assert_eq!(due[0].what.as_deref(), Some("Plug in your iPhone"));
        // A finish tells of no flag.
        h.hold(t("s1", PushEvent::Finished), t0);
        assert_eq!(what(&mut h), None);
    }

    #[test]
    fn a_full_store_sends_instead_of_dropping() {
        let mut h = Held::default();
        let t0 = Instant::now();
        for i in 0..HELD_MAX {
            assert!(h
                .hold(t(&format!("s{i}"), PushEvent::NeedsInput), t0)
                .is_none());
        }
        let back = h.hold(t("one-too-many", PushEvent::NeedsInput), t0);
        assert_eq!(back.map(|t| t.session_id), Some("one-too-many".into()));
        assert!(
            h.hold(t("s0", PushEvent::Finished), t0).is_none(),
            "replaced"
        );
        assert_eq!(h.len(), HELD_MAX);
    }

    #[test]
    fn reached_devices_are_remembered_until_sent() {
        let mut h = Held::default();
        h.hold(t("s1", PushEvent::NeedsInput), Instant::now());
        assert!(!h.reached("s1", "phone"));
        h.mark_reached("s1", "phone");
        assert!(h.reached("s1", "phone") && !h.reached("s1", "tablet"));
        h.sent("s1", PushEvent::NeedsInput);
        assert!(!h.reached("s1", "phone"));
    }

    #[test]
    fn moves_are_sent_unless_a_seen_success() {
        let n = |id: &str, event: &str| Notice {
            event: event.into(),
            session: Some(id.into()),
            ..Notice::test()
        };
        let mut h = Held::default();
        let t0 = Instant::now();
        assert!(h.hold_move(n("a", "moved"), t0).is_none());
        assert!(h.hold_move(n("b", "move_stuck"), t0).is_none());
        assert!(h.hold_move(n("c", "move_failed"), t0).is_none());
        assert!(
            h.hold_move(Notice::test(), t0).is_some(),
            "no session: not held"
        );
        let sent: Vec<String> = h
            .release_moves(|_| true)
            .into_iter()
            .map(|n| n.event)
            .collect();
        let mut sent = sent;
        sent.sort();
        assert_eq!(sent, ["move_failed", "move_stuck"]);
        assert!(h.is_empty());
        h.hold_move(n("a", "moved"), t0);
        assert_eq!(h.release_moves(|_| false).len(), 1, "unseen: sent");
    }

    #[test]
    fn an_offline_wait_is_kept_until_it_is_back_or_forgotten() {
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        let unknown = |_: &mut Transition| Still::Unknown;
        // Its machine is offline at the first idle tick: kept, not sent.
        assert!(h.release(t0, unknown, |_| false, |_| false).is_empty());
        assert_eq!(h.len(), 1);
        // Back and still waiting: it goes.
        let later = t0 + Duration::from_secs(60);
        let due = h.release(later, yes, |_| false, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::NeedsInput)]);
        // Gone again for longer than the detector remembers: forgotten.
        assert!(h.release(later, unknown, |_| false, |_| false).is_empty());
        let gone = later + FORGET_AFTER;
        assert!(h.release(gone, unknown, |_| false, |_| false).is_empty());
        assert!(h.is_empty());
    }

    fn tell(h: &mut Held, message: &str) {
        h.hold_news(News {
            session_id: "s1".into(),
            name: "fix-login".into(),
            profile_label: None,
            message: message.into(),
            at: News::now(),
        });
    }

    fn text(h: &Held, token: &str) -> Option<String> {
        h.news_for("s1", token).map(|n| n.message)
    }

    #[test]
    fn news_goes_when_nobody_knows_of_the_held_wait() {
        let t0 = Instant::now();
        for (still, goes) in [(Still::Unknown, 1), (Still::Waits, 0)] {
            let mut h = Held::default();
            h.hold(t("s1", PushEvent::NeedsInput), t0);
            tell(&mut h, "The build is on the test phone");
            h.release(t0, |_| still, |_| false, |_| false);
            assert_eq!(h.due_news(t0, |_| true).len(), goes, "{still:?}");
            assert_eq!(h.len(), 1, "the wait is kept");
        }
    }

    #[test]
    fn news_stands_behind_a_wait_for_a_while_only() {
        let t0 = Instant::now();
        let mut h = Held::default();
        tell(&mut h, "one");
        h.news_behind_wait("s1", t0);
        // A newer one doesn't bring it forward.
        tell(&mut h, "two");
        assert!(h.due_news(t0, |_| true).is_empty());
        assert_eq!(h.due_news(t0, |_| false), ["s1"], "answered: at once");
        assert_eq!(h.due_news(t0 + BEHIND_WAIT, |_| true), ["s1"]);
        assert_eq!(text(&h, "a").unwrap(), "two · one");
        // A wait one device can't get stays held: no longer than that, either.
        let mut h = Held::default();
        tell(&mut h, "one");
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        assert!(h.due_news(t0, |_| true).is_empty());
        assert!(h.due_news(t0 + BEHIND_WAIT / 2, |_| true).is_empty());
        let later = t0 + BEHIND_WAIT;
        assert_eq!(h.due_news(later, |_| true), ["s1"]);
        // Another question, held while the same news still waits, gets its own time.
        h.hold(t("s1", PushEvent::NeedsInput), later);
        assert!(h.due_news(later, |_| true).is_empty());
        assert_eq!(h.due_news(later + BEHIND_WAIT, |_| true), ["s1"]);
    }

    #[test]
    fn a_session_s_queue_has_an_end() {
        let mut h = Held::default();
        for i in 0..QUEUE_MAX + 5 {
            tell(&mut h, &format!("n{i}"));
        }
        let q = &h.news["s1"].messages;
        assert_eq!((q.len(), q[0].text.as_str()), (QUEUE_MAX, "n5"));
    }

    #[test]
    fn each_device_is_told_what_it_has_not_got_newest_first() {
        let mut h = Held::default();
        tell(&mut h, "one");
        let got = h.news_for("s1", "a").unwrap().at;
        // Told while the push went.
        tell(&mut h, "two");
        h.news_reached("s1", "a", got);
        h.settle_news("s1", &["a", "b"]);
        assert_eq!(text(&h, "a").unwrap(), "two");
        assert_eq!(text(&h, "b").unwrap(), "two · one");
        let got = h.news_for("s1", "a").unwrap().at;
        h.news_reached("s1", "a", got);
        assert_eq!(text(&h, "a"), None);
        // No device now: it waits for one. The one that failed is gone: the other has all.
        h.settle_news("s1", &[]);
        assert!(h.has_news("s1"));
        h.settle_news("s1", &["a"]);
        assert!(h.is_empty());
    }

    #[test]
    fn news_told_again_is_said_once_and_much_of_it_is_counted() {
        let mut h = Held::default();
        for m in ["pass", "fail", "pass"] {
            tell(&mut h, m);
        }
        assert_eq!(text(&h, "a").unwrap(), "pass · fail");
        let long = |c: &str| c.repeat(200);
        for c in ["u", "v", "w", "x", "y", "z"] {
            tell(&mut h, &long(c));
        }
        let said = text(&h, "a").unwrap();
        assert!(said.starts_with(&format!("{} · {}", long("z"), long("y"))));
        assert!(said.ends_with(" · and 3 more"), "{said}");
        assert!(said.len() < NEWS_JOINED_MAX + 50);
    }

    #[test]
    fn news_nobody_took_for_a_week_is_forgotten() {
        let mut h = Held::default();
        tell(&mut h, "one");
        h.news.get_mut("s1").unwrap().messages[0].at -= NEWS_KEEP.as_micros() as u64 + 1;
        tell(&mut h, "two");
        assert_eq!(h.due_news(Instant::now(), |_| false), ["s1"]);
        assert_eq!(text(&h, "a").unwrap(), "two");
    }

    #[test]
    fn a_move_keeps_a_held_wait() {
        let n = |id: &str, event: &str| Notice {
            event: event.into(),
            session: Some(id.into()),
            ..Notice::test()
        };
        let mut h = Held::default();
        let t0 = Instant::now();
        h.hold(t("s1", PushEvent::NeedsInput), t0);
        assert!(h.hold_move(n("s1", "moved"), t0).is_none());
        assert_eq!(h.len(), 2, "both kept");
        assert_eq!(h.release_moves(|_| false).len(), 1);
        let due = h.release(t0, yes, |_| false, |_| false);
        assert_eq!(ids(&due), [("s1", PushEvent::NeedsInput)]);
        // A held finish is replaced by the move, as on the phone.
        let mut h = Held::default();
        h.hold(t("s2", PushEvent::Finished), t0);
        h.hold_move(n("s2", "moved"), t0);
        assert_eq!(h.len(), 1);
        // A stuck move stays when a new wait comes; a "moved" goes.
        h.hold_move(n("s3", "move_stuck"), t0);
        h.hold(t("s3", PushEvent::NeedsInput), t0);
        h.hold(t("s2", PushEvent::NeedsInput), t0);
        assert_eq!(h.len(), 3);
    }
}
