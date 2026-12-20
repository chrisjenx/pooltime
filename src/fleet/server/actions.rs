//! Cross-machine actions a session asks for through the fleet MCP (`fleet_fetch`,
//! `fleet_show_app`): one row per action, kept in memory for [`KEEP`] (a server restart forgets them). Each row has a `watch`
//! that flips once the action is over, so the tool waits on it without polling.
//!
//! A fetch the target refuses short of credentials asks the owner ([`Actions::ask`]): the row
//! carries the open request ([`ActionRow::approval`], listed in snapshots) until the owner
//! answers ([`Actions::decide`]), it expires or the action ends.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::{oneshot, watch};

use crate::fleet::proto::FetchApproval;

/// How long a row is kept after it was started.
pub const KEEP: Duration = Duration::from_secs(3600);
/// At most this many actions run at once for one requesting machine.
pub const MAX_RUNNING: usize = 4;
/// At most this many owner approvals one requesting machine may ask for per [`ASK_WINDOW`].
pub const MAX_ASKS: usize = 6;
pub const ASK_WINDOW: Duration = Duration::from_secs(3600);

/// What an action does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Copy a file from the target machine to the requester.
    Fetch,
    /// Install and launch an app the requester sends in the target's Android emulator.
    ShowApp,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionState {
    Running,
    /// Done: where the file landed on the requester (a fetch), or what the target did (a
    /// show-app).
    Done {
        path: String,
    },
    /// Failed, saying why (`machine X: reason`).
    Failed {
        error: String,
    },
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub struct ActionRow {
    pub id: String,
    pub kind: ActionKind,
    /// The Claude Code profile the requesting session is in.
    pub profile: String,
    /// The machine whose session asked (and that receives the file).
    pub requester: String,
    /// The machine that has the file (a fetch), or shows the app (a show-app).
    pub target: String,
    /// The file on the target (a fetch), or the app on the requester (a show-app).
    pub path: String,
    /// The folder on the requester the file goes into (a fetch; empty for a show-app).
    pub to: String,
    pub state: ActionState,
    pub created: Instant,
    /// The [`ActionRow::uploader`]'s upload of the file, once it started one.
    pub upload_id: Option<String>,
    /// The asking session (its id and name), when it named itself and the requester lists it.
    pub session: Option<(String, String)>,
    /// The owner's approval this running fetch waits for.
    pub approval: Option<FetchApproval>,
}

impl ActionRow {
    /// The machine that uploads the action's file: the target of a fetch, the requester of a
    /// show-app.
    pub fn uploader(&self) -> &str {
        match self.kind {
            ActionKind::Fetch => &self.target,
            ActionKind::ShowApp => &self.requester,
        }
    }

    /// The machine the file is for: the other one.
    pub fn downloader(&self) -> &str {
        match self.kind {
            ActionKind::Fetch => &self.requester,
            ActionKind::ShowApp => &self.target,
        }
    }
}

struct Entry {
    row: ActionRow,
    over: watch::Sender<bool>,
    /// Flips once the action waits for the owner (and back once it doesn't).
    asking: watch::Sender<bool>,
    /// Where the owner's answer goes while [`ActionRow::approval`] is open.
    decision: Option<oneshot::Sender<bool>>,
}

/// Why [`Actions::decide`] took no answer.
#[derive(Debug, PartialEq, Eq)]
pub enum Undecided {
    /// No open request has that id (answered, expired, or the server restarted).
    NotFound,
    /// Its time ran out (its driver closes it in a moment).
    Expired,
}

#[derive(Default)]
pub struct Actions {
    rows: Mutex<HashMap<String, Entry>>,
    /// When each requesting machine last asked for approvals ([`MAX_ASKS`]).
    asks: Mutex<HashMap<String, Vec<Instant>>>,
}

impl Actions {
    fn lock(&self) -> std::sync::MutexGuard<'_, HashMap<String, Entry>> {
        self.rows.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// Record a running fetch by `requester` (in `profile`) of `path` on `target` into `to`; its
    /// id, or why not ([`MAX_RUNNING`] of the requester's are running).
    pub fn start(
        &self,
        profile: &str,
        requester: &str,
        target: &str,
        path: &str,
        to: &str,
        now: Instant,
    ) -> Result<String, String> {
        self.insert(ActionKind::Fetch, profile, requester, target, path, to, now)
    }

    /// Record a running show-app by `requester` (in `profile`) of the app at `path` there on
    /// `target`; its id, or why not ([`MAX_RUNNING`] of the requester's are running, or the
    /// target shows another app already: one at a time).
    pub fn start_show_app(
        &self,
        profile: &str,
        requester: &str,
        target: &str,
        path: &str,
        now: Instant,
    ) -> Result<String, String> {
        self.insert(
            ActionKind::ShowApp,
            profile,
            requester,
            target,
            path,
            "",
            now,
        )
    }

    #[allow(clippy::too_many_arguments)]
    fn insert(
        &self,
        kind: ActionKind,
        profile: &str,
        requester: &str,
        target: &str,
        path: &str,
        to: &str,
        now: Instant,
    ) -> Result<String, String> {
        self.sweep(now);
        let id = format!("a{}", crate::util::random_hex(8));
        let row = ActionRow {
            id: id.clone(),
            kind,
            profile: profile.to_owned(),
            requester: requester.to_owned(),
            target: target.to_owned(),
            path: path.to_owned(),
            to: to.to_owned(),
            state: ActionState::Running,
            created: now,
            upload_id: None,
            session: None,
            approval: None,
        };
        let mut rows = self.lock();
        let running = rows
            .values()
            .filter(|e| e.row.requester == requester && e.row.state == ActionState::Running)
            .count();
        if running >= MAX_RUNNING {
            return Err(format!(
                "too many fetches or app installs running from this machine ({MAX_RUNNING}); wait for one to finish"
            ));
        }
        let showing = |e: &&Entry| {
            e.row.kind == ActionKind::ShowApp
                && e.row.target == target
                && e.row.state == ActionState::Running
        };
        if kind == ActionKind::ShowApp && rows.values().any(|e| showing(&e)) {
            return Err(format!(
                "machine {target} is installing another app right now; try again in a minute"
            ));
        }
        let over = watch::channel(false).0;
        let asking = watch::channel(false).0;
        rows.insert(
            id.clone(),
            Entry {
                row,
                over,
                asking,
                decision: None,
            },
        );
        Ok(id)
    }

    /// Row `id`, for the machine that asked for it only.
    pub fn get(&self, id: &str, requester: &str) -> Option<ActionRow> {
        self.row(id).filter(|r| r.requester == requester)
    }

    /// Row `id`, whoever asks (the routes check the machine themselves).
    pub fn row(&self, id: &str) -> Option<ActionRow> {
        self.lock().get(id).map(|e| e.row.clone())
    }

    /// A receiver that turns `true` once action `id` is over.
    pub fn watch(&self, id: &str) -> Option<watch::Receiver<bool>> {
        self.lock().get(id).map(|e| e.over.subscribe())
    }

    /// The target started the upload `upload_id` of action `id`'s file: recorded while the
    /// action runs and has none yet; false otherwise (the caller deletes the upload).
    pub fn set_upload(&self, id: &str, upload_id: &str) -> bool {
        let mut rows = self.lock();
        match rows.get_mut(id) {
            Some(e) if e.row.state == ActionState::Running && e.row.upload_id.is_none() => {
                e.row.upload_id = Some(upload_id.to_owned());
                true
            }
            _ => false,
        }
    }

    /// End action `id` with `state` (a running row only), waking its waiters: the row as it
    /// ended, or `None` when it was not running. An open approval goes with it.
    pub fn finish(&self, id: &str, state: ActionState) -> Option<ActionRow> {
        let mut rows = self.lock();
        let e = rows.get_mut(id)?;
        if e.row.state != ActionState::Running {
            return None;
        }
        e.row.state = state;
        e.row.approval = None;
        e.decision = None;
        e.asking.send_replace(false);
        e.over.send_replace(true);
        Some(e.row.clone())
    }

    /// The asking session of action `id`: its id and name.
    pub fn set_session(&self, id: &str, session_id: &str, name: &str) {
        if let Some(e) = self.lock().get_mut(id) {
            e.row.session = Some((session_id.to_owned(), name.to_owned()));
        }
    }

    /// A receiver that turns `true` while action `id` waits for the owner.
    pub fn asking(&self, id: &str) -> Option<watch::Receiver<bool>> {
        self.lock().get(id).map(|e| e.asking.subscribe())
    }

    /// Ask the owner about running fetch `id` (`approval.id` is `id`): the receiver of their
    /// answer (`true` approves), or why not: the requester asked [`MAX_ASKS`] times in the last
    /// [`ASK_WINDOW`], or it already waits for the owner about the same file.
    pub fn ask(
        &self,
        approval: FetchApproval,
        now: Instant,
    ) -> Result<oneshot::Receiver<bool>, String> {
        let mut rows = self.lock();
        let Some(e) = rows.get(&approval.id) else {
            return Err("the action was lost".into());
        };
        if e.row.state != ActionState::Running || e.row.approval.is_some() {
            return Err("the action can't ask the owner now".into());
        }
        let same = rows.values().find(|o| {
            o.row.approval.as_ref().is_some_and(|a| {
                a.requester == approval.requester
                    && a.target == approval.target
                    && a.files == approval.files
            })
        });
        if let Some(o) = same {
            return Err(format!(
                "the owner is already asked about this file ({}); call fleet_action_status with that id",
                o.row.id
            ));
        }
        {
            let mut asks = self.asks.lock().unwrap_or_else(|e| e.into_inner());
            asks.retain(|_, at| {
                at.retain(|t| now.saturating_duration_since(*t) < ASK_WINDOW);
                !at.is_empty()
            });
            let mine = asks.entry(approval.requester.clone()).or_default();
            if mine.len() >= MAX_ASKS {
                return Err(format!(
                    "this machine asked the owner about {MAX_ASKS} fetches in the last hour already; wait, or ask the user to share the folder ([actions] fetch_roots)"
                ));
            }
            mine.push(now);
        }
        let (tx, rx) = oneshot::channel();
        let e = rows.get_mut(&approval.id).expect("checked above");
        e.row.approval = Some(approval);
        e.decision = Some(tx);
        e.asking.send_replace(true);
        Ok(rx)
    }

    /// The owner's answer to the open approval `id`, at `now_ms` (Unix ms): the row as it was
    /// asked about. An answer at or after its `expires_at` is refused.
    pub fn decide(&self, id: &str, approve: bool, now_ms: u64) -> Result<ActionRow, Undecided> {
        let mut rows = self.lock();
        let e = rows.get_mut(id).ok_or(Undecided::NotFound)?;
        match (&e.decision, &e.row.approval) {
            (Some(_), Some(a)) if now_ms >= a.expires_at => return Err(Undecided::Expired),
            (Some(_), Some(_)) => {}
            _ => return Err(Undecided::NotFound),
        }
        let Some(tx) = e.decision.take() else {
            return Err(Undecided::NotFound);
        };
        let row = e.row.clone();
        e.row.approval = None;
        e.asking.send_replace(false);
        // The driver may be gone this very moment (it ended the action): nothing to tell then.
        let _ = tx.send(approve);
        Ok(row)
    }

    /// Close the open approval of `id` unanswered (it expired, or its driver stopped): whether
    /// there was one.
    pub fn withdraw(&self, id: &str) -> bool {
        let mut rows = self.lock();
        let Some(e) = rows.get_mut(id) else {
            return false;
        };
        e.decision = None;
        e.asking.send_replace(false);
        e.row.approval.take().is_some()
    }

    /// The open approvals, oldest first.
    pub fn approvals(&self) -> Vec<FetchApproval> {
        let mut out: Vec<FetchApproval> = self
            .lock()
            .values()
            .filter_map(|e| e.row.approval.clone())
            .collect();
        out.sort_by(|a, b| a.created_at.cmp(&b.created_at).then(a.id.cmp(&b.id)));
        out
    }

    /// Forget the rows started over [`KEEP`] ago.
    pub fn sweep(&self, now: Instant) {
        self.lock()
            .retain(|_, e| now.saturating_duration_since(e.row.created) < KEEP);
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[tokio::test]
    async fn rows_are_for_their_requester_finish_once_and_go_after_an_hour() {
        let a = Actions::default();
        let now = Instant::now();
        let id = a
            .start(
                "personal",
                "laptop",
                "mini-1",
                "/Users/me/a.txt",
                "/Users/me",
                now,
            )
            .unwrap();
        assert!(id.starts_with('a') && id.len() == 17, "{id}");
        assert_eq!(a.get(&id, "laptop").unwrap().state, ActionState::Running);
        assert!(a.get(&id, "mini-1").is_none());
        let mut rx = a.watch(&id).unwrap();
        assert!(a.set_upload(&id, "u1"));
        assert!(!a.set_upload(&id, "u2"), "one upload per action");
        let ended = a
            .finish(&id, ActionState::Done { path: "/p".into() })
            .unwrap();
        assert_eq!(ended.upload_id.as_deref(), Some("u1"));
        rx.wait_for(|over| *over).await.unwrap();
        let late = ActionState::Failed {
            error: "late".into(),
        };
        assert!(a.finish(&id, late).is_none());
        let row = a.get(&id, "laptop").unwrap();
        assert_eq!(row.state, ActionState::Done { path: "/p".into() });
        assert_eq!(row.upload_id.as_deref(), Some("u1"));
        a.sweep(now + KEEP - Duration::from_secs(1));
        assert!(a.row(&id).is_some());
        a.sweep(now + KEEP);
        assert!(a.row(&id).is_none());
    }

    #[test]
    fn an_ended_action_takes_no_upload() {
        let a = Actions::default();
        let id = a
            .start("personal", "laptop", "mini-1", "/a", "/b", Instant::now())
            .unwrap();
        let failed = ActionState::Failed {
            error: "machine laptop: offline".into(),
        };
        assert_eq!(a.finish(&id, failed).unwrap().upload_id, None);
        assert!(!a.set_upload(&id, "u1"));
        assert_eq!(a.row(&id).unwrap().upload_id, None);
    }

    #[test]
    fn at_most_four_fetches_run_per_requester() {
        let a = Actions::default();
        let now = Instant::now();
        let ids: Vec<String> = (0..MAX_RUNNING)
            .map(|_| {
                a.start("personal", "laptop", "mini-1", "/a", "/b", now)
                    .unwrap()
            })
            .collect();
        let e = a
            .start("personal", "laptop", "mini-1", "/a", "/b", now)
            .unwrap_err();
        assert_eq!(
            e,
            "too many fetches or app installs running from this machine (4); wait for one to finish"
        );
        assert!(a
            .start("personal", "mini-2", "mini-1", "/a", "/b", now)
            .is_ok());
        a.finish(&ids[0], ActionState::Done { path: "/p".into() });
        assert!(a
            .start("personal", "laptop", "mini-1", "/a", "/b", now)
            .is_ok());
    }

    fn approval(id: &str, requester: &str, path: &str, at: u64) -> FetchApproval {
        FetchApproval {
            id: id.into(),
            profile: "personal".into(),
            requester: requester.into(),
            target: "mini-1".into(),
            files: vec![crate::fleet::proto::ApprovalFile {
                path: path.into(),
                size: 3,
            }],
            reason: "it is in a Claude Code folder".into(),
            created_at: at,
            expires_at: at + 1,
            ..FetchApproval::default()
        }
    }

    #[tokio::test]
    async fn an_ask_is_answered_once_and_listed_until_then() {
        let a = Actions::default();
        let now = Instant::now();
        let id = a
            .start("personal", "laptop", "mini-1", "/a", "/b", now)
            .unwrap();
        let mut asking = a.asking(&id).unwrap();
        let rx = a.ask(approval(&id, "laptop", "/a", 1), now).unwrap();
        asking.wait_for(|on| *on).await.unwrap();
        assert_eq!(a.approvals().len(), 1);
        assert!(
            a.ask(approval(&id, "laptop", "/a", 1), now).is_err(),
            "one ask at a time"
        );
        let asked = a.decide(&id, true, 0).unwrap();
        assert!(asked.approval.is_some());
        assert!(rx.await.unwrap());
        assert!(a.approvals().is_empty());
        assert_eq!(a.decide(&id, false, 0).unwrap_err(), Undecided::NotFound);
        assert_eq!(
            a.decide("a-none", true, 0).unwrap_err(),
            Undecided::NotFound
        );
        // Withdrawn (expired): the waiter learns nothing more, the list empties.
        let id2 = a
            .start("personal", "laptop", "mini-1", "/c", "/b", now)
            .unwrap();
        let rx2 = a.ask(approval(&id2, "laptop", "/c", 2), now).unwrap();
        assert!(a.withdraw(&id2));
        assert!(rx2.await.is_err());
        assert!(a.approvals().is_empty());
        assert_eq!(a.decide(&id2, true, 0).unwrap_err(), Undecided::NotFound);
        // Past its expiry: refused, still open until its driver closes it.
        let late = a
            .start("personal", "laptop", "mini-1", "/e", "/b", now)
            .unwrap();
        let _rx4 = a.ask(approval(&late, "laptop", "/e", 4), now).unwrap();
        assert_eq!(a.decide(&late, true, 5).unwrap_err(), Undecided::Expired);
        assert_eq!(a.decide(&late, true, 9).unwrap_err(), Undecided::Expired);
        assert!(a.decide(&late, true, 4).is_ok(), "before expires_at");
        // Ending the action closes its ask.
        let id3 = a
            .start("personal", "laptop", "mini-1", "/d", "/b", now)
            .unwrap();
        let _rx3 = a.ask(approval(&id3, "laptop", "/d", 3), now).unwrap();
        a.finish(&id3, ActionState::Failed { error: "x".into() });
        assert!(a.approvals().is_empty());
    }

    #[test]
    fn asks_are_limited_per_machine_and_never_twice_for_one_file() {
        let a = Actions::default();
        let now = Instant::now();
        let id = a
            .start("personal", "laptop", "mini-1", "/a", "/b", now)
            .unwrap();
        let _rx = a.ask(approval(&id, "laptop", "/a", 1), now).unwrap();
        let twin = a
            .start("personal", "laptop", "mini-1", "/a", "/b", now)
            .unwrap();
        let e = a.ask(approval(&twin, "laptop", "/a", 2), now).unwrap_err();
        assert!(
            e.contains(&format!("already asked about this file ({id})")),
            "{e}"
        );
        a.finish(&id, ActionState::Done { path: "/p".into() });
        a.finish(&twin, ActionState::Done { path: "/p".into() });
        // 1 ask so far (the refused twin doesn't count); 5 more fit in the hour, then no more.
        for i in 0..MAX_ASKS - 1 {
            let id = a
                .start("personal", "laptop", "mini-1", "/x", "/b", now)
                .unwrap();
            let path = format!("/f{i}");
            drop(a.ask(approval(&id, "laptop", &path, 9), now).unwrap());
            a.finish(&id, ActionState::Done { path: "/p".into() });
        }
        let id = a
            .start("personal", "laptop", "mini-1", "/x", "/b", now)
            .unwrap();
        let e = a.ask(approval(&id, "laptop", "/late", 9), now).unwrap_err();
        assert!(e.contains("6 fetches in the last hour"), "{e}");
        // Another machine has its own allowance, and an hour later this one again.
        let other = a
            .start("personal", "mini-2", "mini-1", "/x", "/b", now)
            .unwrap();
        assert!(a.ask(approval(&other, "mini-2", "/late", 9), now).is_ok());
        assert!(a
            .ask(approval(&id, "laptop", "/late", 9), now + ASK_WINDOW)
            .is_ok());
    }

    #[test]
    fn one_show_app_runs_per_target_and_it_is_uploaded_by_the_requester() {
        let a = Actions::default();
        let now = Instant::now();
        let id = a
            .start_show_app("personal", "laptop", "mini-1", "/a.apk", now)
            .unwrap();
        let row = a.row(&id).unwrap();
        assert_eq!(row.kind, ActionKind::ShowApp);
        assert_eq!((row.uploader(), row.downloader()), ("laptop", "mini-1"));
        assert_eq!(
            a.start_show_app("personal", "mini-2", "mini-1", "/b.apk", now)
                .unwrap_err(),
            "machine mini-1 is installing another app right now; try again in a minute"
        );
        // Another target, or a fetch from the same one, is fine.
        assert!(a
            .start_show_app("personal", "mini-2", "mini-3", "/b.apk", now)
            .is_ok());
        let f = a
            .start("personal", "mini-2", "mini-1", "/a", "/b", now)
            .unwrap();
        let f = a.row(&f).unwrap();
        assert_eq!((f.uploader(), f.downloader()), ("mini-1", "mini-2"));
        a.finish(&id, ActionState::Done { path: "ok".into() });
        assert!(a
            .start_show_app("personal", "mini-2", "mini-1", "/b.apk", now)
            .is_ok());
    }
}
