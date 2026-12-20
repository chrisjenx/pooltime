//! Cross-machine actions a session asks for through the fleet MCP (`fleet_fetch`,
//! `fleet_show_app`): one row per action, kept in memory for [`KEEP`] (a server restart forgets them). Each row has a `watch`
//! that flips once the action is over, so the tool waits on it without polling.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// How long a row is kept after it was started.
pub const KEEP: Duration = Duration::from_secs(3600);
/// At most this many actions run at once for one requesting machine.
pub const MAX_RUNNING: usize = 4;

/// What an action does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Copy a file from the target machine to the requester.
    Fetch,
    /// Install and launch an app the requester sends in the target's Android emulator or iOS
    /// Simulator.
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
}

#[derive(Default)]
pub struct Actions {
    rows: Mutex<HashMap<String, Entry>>,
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
        rows.insert(id.clone(), Entry { row, over });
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
    /// ended, or `None` when it was not running.
    pub fn finish(&self, id: &str, state: ActionState) -> Option<ActionRow> {
        let mut rows = self.lock();
        let e = rows.get_mut(id)?;
        if e.row.state != ActionState::Running {
            return None;
        }
        e.row.state = state;
        e.over.send_replace(true);
        Some(e.row.clone())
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
