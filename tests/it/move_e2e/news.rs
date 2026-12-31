//! An assistant whose process was killed is started for its news, with its conversation, and one that its
//! owner turned off or stopped is not (#661), with real Claude Code. Messages reach sessions on macOS
//! only, so elsewhere this does nothing.

use std::time::Duration;

use serde_json::{json, Value};

use super::rig::{read, Rig, Setup, PROFILE, SESSION_WAIT};
use super::{gate, worktree};

const NEWS: &str = "News for your list";

async fn post(rig: &Rig, path: &str, body: Value) -> Value {
    let r = rig.view.req("POST", &format!("/fleet/v1/lists{path}"));
    let r = r.json(&body).send().await.unwrap();
    let (status, said) = (r.status(), r.text().await.unwrap());
    assert!(status.is_success(), "{path}: {status} {said}");
    serde_json::from_str(&said).unwrap_or_default()
}

/// The rows with which the session was told news.
fn news(rig: &Rig, sid: &str) -> Vec<Value> {
    let t = rig.laptop.transcript(sid).map(|t| read(&t));
    t.unwrap_or_default()
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok())
        .filter(|r| r["type"] == "user" && r["message"].to_string().contains(NEWS))
        .collect()
}

fn told(rig: &Rig, sid: &str) -> usize {
    news(rig, sid).len()
}

async fn has_process(rig: &Rig, sid: &str) -> bool {
    let row = rig.laptop.row(sid).await.ok().flatten();
    row.is_some_and(|r| r["pid"].is_number())
}

/// Nothing starts it, for as long as three looks take.
async fn stays_down(rig: &Rig, sid: &str, news: usize, why: &str) {
    for _ in 0..16 {
        tokio::time::sleep(Duration::from_secs(1)).await;
        if has_process(rig, sid).await || told(rig, sid) != news {
            rig.fail(&format!("it was started, though {why}")).await;
        }
    }
}

/// The server knows that it has no process.
async fn seen_down(rig: &Rig, sid: &str) {
    rig.wait("the fleet to see it down", SESSION_WAIT, async |r| {
        let snap = r.view.snapshot().await?;
        let s = snap.sessions.iter().find(|s| s.info.session_id == sid)?;
        s.info.status.is_none().then_some(())
    })
    .await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_killed_assistant_is_back_for_its_news_and_one_that_is_off_is_not() {
    let Some(_turn) = gate().await.filter(|_| cfg!(target_os = "macos")) else {
        return;
    };
    let setup = Setup {
        messages: true,
        ..Setup::default()
    };
    let rig = Rig::new(setup).await;
    let s = rig.start_session(&worktree(&rig, "assistant")).await;
    let sid = s.sid.as_str();
    let made = post(
        &rig,
        "",
        json!({"profile": &PROFILE[1..], "project": "acme/shop", "title": "Shop"}),
    )
    .await;
    let list = format!("/{}", made["id"].as_str().unwrap());
    let say = async |id: &str| {
        let body = json!({"text": "Paint the shed", "send_id": id});
        post(&rig, &format!("{list}/messages"), body).await;
    };
    post(&rig, &list, json!({"assistant": sid, "running": "off"})).await;

    rig.laptop.power_cut(false);
    seen_down(&rig, sid).await;
    say("one").await;
    stays_down(&rig, sid, 0, "it is turned off").await;

    post(&rig, &list, json!({"running": "on"})).await;
    rig.wait("it to be started for its news", SESSION_WAIT, async |r| {
        (told(r, sid) == 1 && has_process(r, sid).await).then_some(())
    })
    .await;
    // With its conversation, and as nobody's words but pooltime's.
    let t = read(&rig.laptop.transcript(sid).unwrap());
    let row = &news(&rig, sid)[0];
    assert_eq!(row["origin"]["kind"], "peer", "{row}");
    assert!(t.contains("say ok"), "its first message");
    assert!(
        !t.contains("Paint the shed"),
        "the owner's words are on the list"
    );

    // Stopped by its user: it stays so, whatever the list says.
    rig.laptop.cli.stop_session(sid).await.unwrap();
    seen_down(&rig, sid).await;
    let lists = rig.lists();
    lists.shown(&list[1..], pooltime::util::now_ms()).unwrap();
    say("two").await;
    stays_down(&rig, sid, 1, "it was stopped").await;
}
