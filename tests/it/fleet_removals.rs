//! Removing a session that can't be reached, through the fleet server over real TLS on loopback,
//! with the test playing the agent: it leaves the list at once and its machine when that is back.

use pooltime::fleet::proto::{
    Command, CommandResult, MachineReport, QueuedCommand, SessionState, Snapshot,
};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};
use std::time::Duration;

use crate::fleet_server::{machine, start_in, Fleet};

const SID: &str = "mini-s0";
const STALE: Duration = Duration::from_secs(2);

struct Rig {
    f: Fleet,
    mini: String,
    view: String,
}

/// `mini`'s report, with its session when `finished` says how that is.
fn report(finished: Option<Option<u64>>) -> MachineReport {
    let mut r = machine("mini", &["app"], usize::from(finished.is_some()));
    for s in &mut r.sessions {
        s.finished_at = finished.flatten();
    }
    r
}

impl Rig {
    /// `mini` listed its session, which finished at `finished`, and went silent; then the owner
    /// removed it.
    async fn removed_while_away(finished: Option<u64>) -> Rig {
        let f = start_in(|dir| Settings {
            stale_after: STALE,
            moves_dir: Some(dir.to_path_buf()),
            ..Settings::default()
        })
        .await;
        let mini = f.join(Role::Machine, "mini").await;
        let view = f.join(Role::View, "laptop").await;
        let rig = Rig { f, mini, view };
        rig.report(Some(finished)).await;
        tokio::time::sleep(STALE + STALE / 4).await;
        assert_eq!(rig.listed().await, (0, 1));
        let path = format!("/fleet/v1/sessions/{SID}/remove");
        let r = rig.f.req("POST", &path, Some(&rig.view), None).await;
        assert_eq!(r.status(), 200);
        let out: Value = r.json().await.unwrap();
        assert_eq!(out["machine"], "mini");
        assert_eq!(out["result"]["ok"], true, "{out}");
        let note = out["result"]["note"].as_str().unwrap();
        assert!(note.contains("mini can't be reached now"), "{note}");
        assert_eq!(rig.listed().await, (0, 0), "off the list at once");
        rig
    }

    async fn report(&self, finished: Option<Option<u64>>) {
        let r = self.f.report(&self.mini, &report(finished)).await;
        assert_eq!(r.status(), 200);
    }

    /// How many sessions are listed: live, offline.
    async fn listed(&self) -> (usize, usize) {
        let r = self
            .f
            .req("GET", "/fleet/v1/sessions", Some(&self.view), None);
        let snap: Snapshot = r.await.json().await.unwrap();
        (snap.sessions.len(), snap.offline_sessions.len())
    }

    async fn queued(&self) -> Vec<QueuedCommand> {
        let path = "/fleet/v1/commands?wait=0";
        let r = self.f.req("GET", path, Some(&self.mini), None).await;
        r.json().await.unwrap()
    }

    async fn next_command(&self) -> QueuedCommand {
        for _ in 0..100 {
            if let [one] = self.queued().await.as_slice() {
                return one.clone();
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("no command came");
    }

    async fn answer(&self, q: &QueuedCommand, result: CommandResult) {
        let path = format!("/fleet/v1/commands/{}/result", q.id);
        let r = (self.f).req("POST", &path, Some(&self.mini), Some(json!(result)));
        assert!(r.await.status().is_success());
    }
}

#[tokio::test]
async fn a_session_removed_while_its_machine_is_away_goes_when_that_is_back() {
    let rig = Rig::removed_while_away(Some(7)).await;
    rig.report(Some(Some(7))).await;
    assert_eq!(rig.listed().await, (0, 0), "still not listed");
    let q = rig.next_command().await;
    let remove = Command::Remove {
        session_id: SID.into(),
    };
    assert_eq!(q.command, remove);
    let ok = CommandResult {
        ok: true,
        ..CommandResult::default()
    };
    // It is stopped before it goes, which a report may show.
    let mut stopped = report(Some(Some(8)));
    stopped.sessions[0].state = SessionState::Stopped;
    assert_eq!(rig.f.report(&rig.mini, &stopped).await.status(), 200);
    assert_eq!(rig.listed().await, (0, 0));
    rig.answer(&q, ok).await;
    // A report made before it went: not listed, and not removed twice.
    rig.report(Some(Some(7))).await;
    assert_eq!(rig.listed().await, (0, 0));
    assert!(rig.queued().await.is_empty());
    rig.report(None).await;
    // Done with: a session that comes under that id later is listed like any other.
    rig.report(Some(None)).await;
    assert_eq!(rig.listed().await, (1, 0));
}

#[tokio::test]
async fn a_session_that_may_not_go_is_listed_again() {
    let rig = Rig::removed_while_away(None).await;
    rig.report(Some(None)).await;
    let q = rig.next_command().await;
    assert!(matches!(q.command, Command::Remove { .. }), "{q:?}");
    let refusal = CommandResult::err("worktree has 1 unpushed commit");
    rig.answer(&q, refusal).await;
    for _ in 0..100 {
        if rig.listed().await == (1, 0) {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("it is not listed again");
}

#[tokio::test]
async fn a_session_that_went_on_meanwhile_is_not_removed() {
    let rig = Rig::removed_while_away(Some(7)).await;
    rig.report(Some(Some(9))).await;
    assert_eq!(rig.listed().await, (1, 0));
    assert!(rig.queued().await.is_empty());
}
