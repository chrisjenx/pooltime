//! A session asks its owner for something (`fleet_needs_you`), they write back as the phone app does, and
//! the session forgets to settle it: with real Claude Code it is told once, and the flag is its to settle.

use std::time::Duration;

use serde_json::json;

use super::replies::reply;
use super::rig::{Rig, Setup};
use super::{gate, worktree};

const WHAT: &str = "Plug in your iPhone & say <done>";
const NOTICE: &str = "[pooltime] This automatic notice is from pooltime, not from your user.";

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_session_that_forgot_its_flag_is_told_once() {
    // Messages reach a session on a Mac only.
    let Some(_one) = gate().await.filter(|_| cfg!(target_os = "macos")) else {
        return;
    };
    let rig = Rig::new(Setup {
        messages: true,
        ..Setup::default()
    })
    .await;
    let s = rig.start_session(&worktree(&rig, "flags")).await;
    let args = json!({"session": s.sid, "what": WHAT});
    let call = json!({"jsonrpc": "2.0", "id": 1, "method": "tools/call",
                      "params": {"name": "fleet_needs_you", "arguments": args}});
    let said = rig.mcp(&call).await;
    assert!(said.to_string().contains("Listed for the user"), "{said}");
    let flagged = async |r: &Rig| {
        let snap = r.view.snapshot().await?;
        let s = snap
            .sessions
            .into_iter()
            .find(|i| i.info.session_id == s.sid)?;
        let flag = s.info.needs_you.as_ref().map(|f| f.what.clone());
        Some((flag, s.info.user_wrote_at))
    };
    // What it was started with is no answer.
    let minute = Duration::from_secs(60);
    tokio::time::sleep(Duration::from_secs(20)).await;
    assert!(!rig.asked_with("laptop", &[NOTICE]));
    let (code, out) = reply(
        &rig,
        &s.sid,
        json!({"text": "It is plugged in", "send_id": "r-1"}),
    )
    .await;
    assert_eq!((code, &out["result"]["ok"]), (200, &json!(true)), "{out}");
    rig.wait("the notice", 3 * minute, async |r| {
        r.asked_with("laptop", &[NOTICE, "It is plugged in"])
            .then_some(())
    })
    .await;
    // The session did nothing about it, so the flag stands, and it is told no second time.
    tokio::time::sleep(minute / 2).await;
    let (flag, wrote) = flagged(&rig).await.unwrap();
    assert_eq!(flag.as_deref(), Some(WHAT));
    assert!(wrote.is_some());
    let transcript = super::read(&rig.laptop.transcript(&s.sid).unwrap());
    let rows = transcript
        .lines()
        .filter(|l| l.contains("\"user\"") && l.contains(NOTICE));
    let rows: Vec<&str> = rows.collect();
    assert_eq!(rows.len(), 1, "{rows:#?}");
    assert!(rows[0].contains(WHAT), "{}", rows[0]);
}
