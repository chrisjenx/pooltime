//! Switching between Claude Code profiles in `pooltime view`, with the bytes a terminal sends.

use pooltime::fleet::proto::{MachineInfo, ProfileInfo, Snapshot};
use tokio::sync::broadcast;

use crate::view_crash::{fleet, session};
use crate::view_ends::View;

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn esc_p_in_one_go_switches_and_p_is_typed() {
    let of = |id: &str, label: &str| ProfileInfo {
        id: id.into(),
        label: label.into(),
        ..Default::default()
    };
    let snap = Snapshot {
        machines: vec![MachineInfo {
            name: "desk".into(),
            online: true,
            profiles: vec![of("claude-home", "Home"), of("claude-work", "Work")],
            ..Default::default()
        }],
        sessions: vec![session("desk", "one", "claude")],
        ..Default::default()
    };
    let server = fleet(snap, broadcast::channel(1).0).await;
    let mut v = View::start(&server);
    v.shows("All profiles").await;
    v.keys(b"please");
    v.shows("❯ please").await;
    v.shows("All profiles").await;
    v.keys(b"\x1bp");
    v.shows("Home ▾").await;
    v.keys(b"\x1bp");
    v.shows("Work ▾").await;
    v.shows("❯ please").await;
    // What a Mac terminal types for opt+p unless it is told otherwise, once the prompt is empty.
    v.keys(b"\x15");
    v.shows("❯ describe a task").await;
    v.keys("π".as_bytes());
    v.shows("All profiles").await;
    v.shows("❯ describe a task").await;
}
