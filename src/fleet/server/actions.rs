//! Cross-machine actions a session asks for through the fleet MCP (`fleet_fetch`): one row per
//! action, kept in memory for [`KEEP`] (a server restart forgets them). Each row has a `watch`
//! that flips once the action is over, so the tool waits on it without polling.

use std::collections::HashMap;
use std::sync::Mutex;
use std::time::{Duration, Instant};

use tokio::sync::watch;

/// How long a row is kept after it was started.
pub const KEEP: Duration = Duration::from_secs(3600);

/// What an action does.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum ActionKind {
    /// Copy a file from the target machine to the requester.
    Fetch,
}

#[derive(Clone, Debug, PartialEq, Eq)]
pub enum ActionState {
    Running,
    /// Done: where the file landed on the requester.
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
    /// The machine that has the file.
    pub target: String,
    /// The file on the target.
    pub path: String,
    /// The folder on the requester it goes into.
    pub to: String,
    pub state: ActionState,
    pub created: Instant,
    /// The target's upload of the file, once it started one.
    pub upload_id: Option<String>,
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
    /// id.
    pub fn start(
        &self,
        profile: &str,
        requester: &str,
        target: &str,
        path: &str,
        to: &str,
        now: Instant,
    ) -> String {
        self.sweep(now);
        let id = format!("a{}", crate::util::random_hex(8));
        let row = ActionRow {
            id: id.clone(),
            kind: ActionKind::Fetch,
            profile: profile.to_owned(),
            requester: requester.to_owned(),
            target: target.to_owned(),
            path: path.to_owned(),
            to: to.to_owned(),
            state: ActionState::Running,
            created: now,
            upload_id: None,
        };
        let over = watch::channel(false).0;
        self.lock().insert(id.clone(), Entry { row, over });
        id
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

    /// The target started the upload `upload_id` of action `id`'s file.
    pub fn set_upload(&self, id: &str, upload_id: &str) {
        if let Some(e) = self.lock().get_mut(id) {
            e.row.upload_id = Some(upload_id.to_owned());
        }
    }

    /// End action `id` with `state` (a running row only), waking its waiters.
    pub fn finish(&self, id: &str, state: ActionState) {
        let mut rows = self.lock();
        let Some(e) = rows.get_mut(id) else { return };
        if e.row.state != ActionState::Running {
            return;
        }
        e.row.state = state;
        e.over.send_replace(true);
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
        let id = a.start(
            "personal",
            "laptop",
            "mini-1",
            "/Users/me/a.txt",
            "/Users/me",
            now,
        );
        assert!(id.starts_with('a') && id.len() == 17, "{id}");
        assert_eq!(a.get(&id, "laptop").unwrap().state, ActionState::Running);
        assert!(a.get(&id, "mini-1").is_none());
        let mut rx = a.watch(&id).unwrap();
        a.set_upload(&id, "u1");
        a.finish(&id, ActionState::Done { path: "/p".into() });
        rx.wait_for(|over| *over).await.unwrap();
        a.finish(
            &id,
            ActionState::Failed {
                error: "late".into(),
            },
        );
        let row = a.get(&id, "laptop").unwrap();
        assert_eq!(row.state, ActionState::Done { path: "/p".into() });
        assert_eq!(row.upload_id.as_deref(), Some("u1"));
        a.sweep(now + KEEP - Duration::from_secs(1));
        assert!(a.row(&id).is_some());
        a.sweep(now + KEEP);
        assert!(a.row(&id).is_none());
    }
}
