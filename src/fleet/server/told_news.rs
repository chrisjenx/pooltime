//! What a session last told its owner (Claude Code's `PushNotification`), for its row in every
//! view ([`SessionInfo::news`]): unseen until a view or the app says the owner saw it, then kept
//! until the session has something newer. The server's, keyed by session id (which a move keeps),
//! and kept in `fleet.db` beside the flags. The messages are never logged. What of it still goes
//! to a phone is [`super::push`]'s.
//!
//! [`SessionInfo::news`]: crate::fleet::proto::SessionInfo::news

use serde::{Deserialize, Serialize};

use super::needs_you::NeedsYouStore;
use super::push::gate;
use super::FleetState;
use crate::fleet::proto::SessionNews;

/// The most messages kept that the owner has not seen: the oldest go first.
const UNSEEN_MAX: usize = 100;

/// One thing told.
#[derive(Clone, PartialEq, Serialize, Deserialize)]
struct Line {
    /// Unix microseconds, never the same twice in a session.
    at: u64,
    text: String,
}

/// What a session told its owner, as far as a view shows it. No `Debug`: it is never logged.
#[derive(Clone, Serialize, Deserialize)]
pub struct Told {
    last: Line,
    /// Not seen yet, the oldest first; the last one is `last`.
    unseen: Vec<Line>,
    /// The session has said something newer: once seen, this goes.
    over: bool,
    /// Whether a turn, or work it started, ran when the session was last reported.
    busy: bool,
    /// Whether a turn ran then.
    turn: bool,
    /// A turn began since, while work the session started before still ran.
    again: bool,
    /// Whether it waited for an answer then.
    asks: bool,
}

/// What a session was reported to be doing.
#[derive(Clone, Copy)]
pub struct Doing {
    /// A turn, or work it started, runs.
    pub busy: bool,
    /// A turn runs.
    pub turn: bool,
    /// It asks its owner something.
    pub asks: bool,
    /// It has a text of its own to show.
    pub has_text: bool,
}

impl Told {
    /// `text` is told after what `old` has, by a session that `asks` its owner something or not.
    pub fn new(old: Option<&Told>, text: &str, asks: bool) -> Told {
        let at = gate::News::now();
        let last = Line {
            at: old.map_or(at, |o| at.max(o.last.at + 1)),
            text: text.to_owned(),
        };
        let mut unseen = old.map(|o| o.unseen.clone()).unwrap_or_default();
        unseen.retain(|l| l.text != last.text);
        unseen.push(last.clone());
        let extra = unseen.len().saturating_sub(UNSEEN_MAX);
        unseen.drain(..extra);
        Told {
            last,
            unseen,
            over: false,
            // Its own turn told it, whatever the last report says.
            busy: true,
            turn: true,
            again: false,
            asks,
        }
    }

    pub fn at(&self) -> u64 {
        self.last.at
    }

    /// Whether the owner has still to see what was told at `at`.
    pub fn has_unseen(&self, at: u64) -> bool {
        self.unseen.iter().any(|l| l.at == at)
    }

    /// The owner saw what was told up to `at`. Whether that changes anything.
    pub fn see(&mut self, at: u64) -> bool {
        let before = self.unseen.len();
        self.unseen.retain(|l| l.at > at);
        self.unseen.len() != before
    }

    /// The session has something newer to show. Whether that changes anything.
    pub fn outdate(&mut self) -> bool {
        !std::mem::replace(&mut self.over, true)
    }

    /// The session was reported `doing` this. Its next prompt, its question and its result are
    /// newer than this. While work it started goes on, the end of the turn that told this is no
    /// result yet, but that of a later turn is. Whether anything changes.
    pub fn reported(&mut self, doing: Doing) -> bool {
        let Doing {
            busy,
            turn,
            asks,
            has_text,
        } = doing;
        let before = (self.busy, self.turn, self.again, self.asks);
        let prompt = busy && !self.busy && !self.asks;
        let ended = (!busy && self.busy) || (!turn && self.turn && self.again);
        let result = ended && !asks && has_text;
        let question = asks && !self.asks;
        self.again |= turn && !self.turn && self.busy && !self.asks;
        (self.busy, self.turn, self.asks) = (busy, turn, asks);
        let changed = before != (self.busy, self.turn, self.again, self.asks);
        let outdated = (prompt || result || question) && self.outdate();
        changed || outdated
    }

    /// Nothing of it shows any more.
    pub fn is_done(&self) -> bool {
        self.over && self.unseen.is_empty()
    }

    /// As the views get it: all that is unseen as one, the newest first, or what was seen last.
    /// None of it is left out, as seeing this is seeing all of it.
    pub fn shown(&self) -> Option<SessionNews> {
        if self.is_done() {
            return None;
        }
        let text = match self.unseen.is_empty() {
            true => self.last.text.clone(),
            false => {
                let texts: Vec<_> = self.unseen.iter().rev().map(|l| l.text.as_str()).collect();
                texts.join(" · ")
            }
        };
        Some(SessionNews {
            text,
            at: self.last.at,
            seen: self.unseen.is_empty(),
        })
    }
}

impl FleetState {
    /// `session_id` told its owner `text` (one line). When: what [`FleetState::see_news`] takes.
    pub(super) fn tell_news(&self, session_id: &str, text: &str) -> u64 {
        let at = self.registry().tell_news(session_id, text);
        self.keep_news();
        self.bump();
        at
    }

    /// The owner saw the news of `session_id` up to that of `at`: every view shows it so, and
    /// what of it waits to go to a phone doesn't go.
    pub(super) async fn see_news(&self, session_id: &str, at: u64) {
        if self.registry().see_news(session_id, at) {
            self.keep_news();
            self.bump();
        }
        super::push::news_seen(self, session_id, at).await;
    }

    /// The owner wrote to `session_id`, whose last news was told at `at`: once seen, that is over.
    pub(super) fn wrote_to(&self, session_id: &str, at: Option<u64>) {
        let mut registry = self.registry();
        if at.is_none() || registry.news_at(session_id) != at {
            return;
        }
        registry.outdate_news(session_id);
        drop(registry);
        self.keep_news();
        self.bump();
    }

    /// Write down what changed of the sessions' news.
    pub(super) fn keep_news(&self) {
        // Held from reading what changed to writing it, so an older state never goes last.
        self.write_news(self.needs_you().as_ref());
    }

    /// [`FleetState::keep_news`] into `store`, whose lock the caller holds.
    pub(super) fn write_news(&self, store: Option<&NeedsYouStore>) {
        let changed = self.registry().news_changed();
        let Some(store) = store else {
            return;
        };
        for (id, told) in changed {
            if let Err(e) = store.put_news(&id, told.as_ref()) {
                tracing::warn!("a session's news won't outlast a restart: {e:#}");
            }
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn text(t: &Told) -> Option<(String, bool)> {
        t.shown().map(|n| (n.text, n.seen))
    }

    fn is(text: &str, seen: bool) -> Option<(String, bool)> {
        Some((text.to_owned(), seen))
    }

    #[test]
    fn several_unseen_are_one_the_newest_first_and_each_is_seen_up_to_its_time() {
        let one = Told::new(None, "one", false);
        let two = Told::new(Some(&one), "two", false);
        assert!(two.at() > one.at(), "never the same time twice");
        assert_eq!(text(&two), is("two · one", false));
        // A view that had only the first: the second is still unseen.
        let mut t = two.clone();
        assert!(t.see(one.at()));
        assert_eq!(text(&t), is("two", false));
        assert!(!t.see(one.at()), "nothing new to say");
        assert!(t.see(two.at()));
        assert_eq!(text(&t), is("two", true));
        // Said again in the same words, it is there once, and unseen again.
        let again = Told::new(Some(&two), "one", false);
        assert_eq!(text(&again), is("one · two", false));
        let again = Told::new(Some(&t), "two", false);
        assert_eq!(text(&again), is("two", false));
    }

    /// `busy`, `asks` and `has_text` of one report, with no work of its own in the background.
    type Reported = (bool, bool, bool);

    fn doing(busy: bool, turn: bool, asks: bool, has_text: bool) -> Doing {
        Doing {
            busy,
            turn,
            asks,
            has_text,
        }
    }

    #[test]
    fn a_later_turns_result_is_newer_while_background_work_goes_on() {
        let mut t = Told::new(None, "news", false);
        t.see(t.at());
        // The turn that told it ends, and its background work goes on.
        t.reported(doing(true, false, false, true));
        t.reported(doing(true, false, false, true));
        assert_eq!(text(&t), is("news", true));
        // A later turn: until that ends, there is nothing newer.
        t.reported(doing(true, true, false, true));
        assert_eq!(text(&t), is("news", true));
        let mut silent = t.clone();
        t.reported(doing(true, false, false, true));
        assert_eq!(text(&t), None);
        silent.reported(doing(true, false, false, false));
        assert_eq!(text(&silent), is("news", true));
    }

    #[test]
    fn seen_news_goes_for_something_newer_and_unseen_news_waits_for_the_owner() {
        // What is reported next (busy, asks, has a text), and whether it is newer than the news.
        let cases: [(&str, &[Reported], bool); 9] = [
            ("it works on", &[(true, false, true)], false),
            ("it ends with a result", &[(false, false, true)], true),
            ("it ends without a word", &[(false, false, false)], false),
            (
                "a prompt after that",
                &[(false, false, false), (true, false, false)],
                true,
            ),
            ("it asks", &[(false, true, false)], true),
            ("it asks while it works", &[(true, true, false)], true),
            (
                "it asks, and is answered",
                &[(false, true, false), (true, false, false)],
                true,
            ),
            ("nothing changes", &[(true, false, false); 3], false),
            (
                "it stays ended",
                &[(false, false, false), (false, false, true)],
                false,
            ),
        ];
        for (what, reports, newer) in cases {
            let mut unseen = Told::new(None, "news", false);
            let mut seen = unseen.clone();
            seen.see(seen.at());
            for (busy, asks, has_text) in reports {
                unseen.reported(doing(*busy, *busy && !*asks, *asks, *has_text));
                seen.reported(doing(*busy, *busy && !*asks, *asks, *has_text));
            }
            assert_eq!(text(&unseen), is("news", false), "{what}");
            assert_eq!(seen.shown().is_none(), newer, "{what}");
            assert_eq!(seen.is_done(), newer, "{what}");
            unseen.see(unseen.at());
            assert_eq!(unseen.shown().is_none(), newer, "{what}, then seen");
        }
    }

    #[test]
    fn news_told_at_a_question_outlasts_its_answer() {
        let mut t = Told::new(None, "news", true);
        t.see(t.at());
        t.reported(doing(false, false, true, false));
        t.reported(doing(true, true, false, false));
        assert_eq!(text(&t), is("news", true));
    }

    #[test]
    fn all_that_is_unseen_shows_however_long() {
        let texts = ["a".repeat(900), "b".repeat(900)];
        let one = Told::new(None, &texts[0], false);
        let two = Told::new(Some(&one), &texts[1], false);
        let all = format!("{} · {}", texts[1], texts[0]);
        assert_eq!(text(&two), is(&all, false));
    }

    #[test]
    fn at_most_a_hundred_unseen_are_kept() {
        let mut t = Told::new(None, "0", false);
        for n in 1..=UNSEEN_MAX {
            t = Told::new(Some(&t), &n.to_string(), false);
        }
        assert_eq!(t.unseen.len(), UNSEEN_MAX);
        assert_eq!(t.unseen[0].text, "1");
    }

    mod served {
        use std::path::Path;
        use std::sync::Arc;
        use std::time::Duration;

        use axum::http::StatusCode;

        use super::*;
        use crate::fleet::proto::{
            Automated, MachineReport, NewsOutcome, SessionInfo, SessionState, ShellWait,
        };
        use crate::fleet::server::auth::{CodeTrust, FleetAuth, JoinCode, Role};
        use crate::fleet::server::{push, Settings};

        fn open(dir: &Path) -> Arc<FleetState> {
            let db = dir.join("fleet.db");
            FleetState::new(
                FleetAuth::open(&db).unwrap(),
                Settings {
                    fleet_db: Some(db),
                    stale_after: Duration::from_secs(3600),
                    ..Settings::default()
                },
            )
        }

        fn info(state: SessionState) -> SessionInfo {
            SessionInfo {
                session_id: "s1".into(),
                state,
                detail: Some("Fixing it".into()),
                ..Default::default()
            }
        }

        /// `m1` reports `s1` so, as the route does.
        fn report(state: &FleetState, info: SessionInfo) {
            let r = MachineReport {
                sessions: vec![info],
                ..Default::default()
            };
            state.registry().report("m1", r, std::time::Instant::now());
            state.keep_news();
        }

        fn news(state: &FleetState) -> Option<(String, bool)> {
            let snap = state.snapshot();
            let news = snap.sessions[0].info.news.clone();
            news.map(|n| (n.text, n.seen))
        }

        async fn tell(state: &FleetState, text: &str) -> NewsOutcome {
            push::news(state, "s1", text).await
        }

        async fn see(state: &FleetState) {
            let at = state.registry().news_at("s1").unwrap();
            state.see_news("s1", at).await;
        }

        #[tokio::test]
        async fn it_shows_with_push_off_and_outlasts_a_restart() {
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            assert_eq!(tell(&state, "The build is\nup").await, NewsOutcome::Shown);
            assert_eq!(news(&state), is("The build is up", false));
            // What an agent reports there is ignored.
            let mut said = info(SessionState::Working);
            said.news = Some(SessionNews {
                text: "made up".into(),
                ..Default::default()
            });
            report(&state, said);
            assert_eq!(news(&state), is("The build is up", false));
            drop(state);

            let state = open(d.path());
            report(&state, info(SessionState::Working));
            assert_eq!(news(&state), is("The build is up", false));
            see(&state).await;
            assert_eq!(news(&state), is("The build is up", true));
            drop(state);

            let state = open(d.path());
            report(&state, info(SessionState::Working));
            assert_eq!(news(&state), is("The build is up", true));
            // Its result, and that is so after another restart too.
            report(&state, info(SessionState::Done));
            assert_eq!(news(&state), None);
            drop(state);
            let state = open(d.path());
            report(&state, info(SessionState::Done));
            assert_eq!(news(&state), None);
        }

        #[tokio::test]
        async fn a_flag_is_newer_in_new_words_only_and_that_is_kept_at_once() {
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            state.raise_flag("s1", "Plug it in", false).unwrap();
            tell(&state, "one").await;
            see(&state).await;
            // It only says that it can do nothing else now.
            state.raise_flag("s1", "Plug it in", true).unwrap();
            state.settle_flag("s1").unwrap();
            assert_eq!(news(&state), is("one", true));
            state.raise_flag("s1", "Unlock it", false).unwrap();
            assert_eq!(news(&state), None);
            drop(state);
            // With no report since.
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            assert_eq!(news(&state), None);
        }

        #[tokio::test]
        async fn a_scripts_flag_from_before_the_news_is_not_newer_after_a_restart() {
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            let now = crate::util::now_ms();
            let waits = |since: u64| {
                let mut s = info(SessionState::Working);
                s.shell_waits = vec![ShellWait {
                    shell_id: "b1".into(),
                    what: "Look at it".into(),
                    since,
                    ..Default::default()
                }];
                s
            };
            report(&state, waits(now - 60_000));
            tell(&state, "one").await;
            see(&state).await;
            drop(state);
            let state = open(d.path());
            report(&state, waits(now - 60_000));
            assert_eq!(news(&state), is("one", true));
            drop(state);
            let state = open(d.path());
            report(&state, waits(now + 60_000));
            assert_eq!(news(&state), None);
        }

        #[tokio::test]
        async fn an_automated_session_shows_none_and_a_removed_one_leaves_none() {
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            tell(&state, "one").await;
            let tag = |t| state.registry().set_automated("s1", t);
            tag(Some(Automated::default()));
            assert_eq!(news(&state), None);
            assert_eq!(tell(&state, "two").await, NewsOutcome::Off);
            tag(None);
            assert_eq!(news(&state), is("one", false));
            state.forget_flag("s1").unwrap();
            assert_eq!(news(&state), None);
            drop(state);
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            assert_eq!(news(&state), None);
        }

        #[tokio::test]
        async fn the_owners_words_are_newer_than_what_was_told_before_them() {
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            state.wrote_to("s1", None);
            tell(&state, "one").await;
            let before = state.registry().news_at("s1");
            tell(&state, "two").await;
            see(&state).await;
            // Told while the words were on their way.
            state.wrote_to("s1", before);
            assert_eq!(news(&state), is("two", true));
            let last = state.registry().news_at("s1");
            state.wrote_to("s1", last);
            assert_eq!(news(&state), None);
        }

        #[tokio::test]
        async fn a_view_says_what_was_seen_and_a_machine_cant() {
            use tower::ServiceExt;
            let d = tempfile::tempdir().unwrap();
            let state = open(d.path());
            report(&state, info(SessionState::Working));
            tell(&state, "one").await;
            let at = state.registry().news_at("s1").unwrap();
            let token = |role, name: &str| {
                let (ttl, url) = (Duration::from_secs(60), "https://fleet.example");
                let code = state
                    .auth
                    .create_join_code(role, name, ttl, url, CodeTrust::System)
                    .unwrap();
                let code = JoinCode::decode(&code).unwrap().code;
                state.auth.redeem(&code).unwrap().0
            };
            let post = async |token: &str, id: &str, body: String| {
                let r = axum::http::Request::post(format!("/fleet/v1/sessions/{id}/news"))
                    .header("authorization", format!("Bearer {token}"))
                    .header("content-type", "application/json")
                    .header(
                        crate::fleet::proto::VERSION_HEADER,
                        crate::fleet::proto::PROTOCOL_VERSION,
                    )
                    .body(axum::body::Body::from(body))
                    .unwrap();
                let app = crate::fleet::server::router(state.clone());
                app.oneshot(r).await.unwrap().status()
            };
            let (view, machine) = (token(Role::View, "v"), token(Role::Machine, "m1"));
            let body = format!(r#"{{"seen": {at}}}"#);
            assert_eq!(
                post(&machine, "s1", body.clone()).await,
                StatusCode::FORBIDDEN
            );
            assert_eq!(
                post(&view, "s1", "{}".into()).await,
                StatusCode::BAD_REQUEST
            );
            assert_eq!(post(&view, "no", body.clone()).await, StatusCode::NOT_FOUND);
            assert_eq!(news(&state), is("one", false));
            for _ in 0..2 {
                assert_eq!(post(&view, "s1", body.clone()).await, StatusCode::OK);
                assert_eq!(news(&state), is("one", true));
            }
        }
    }
}
