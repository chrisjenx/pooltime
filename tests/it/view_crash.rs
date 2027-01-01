//! `pooltime view` on a terminal, with a session open while machines go offline and come back
//! (#452): the fleet's lists wait until the session is left, and all of them are taken in then.

use std::time::Duration;

use axum::routing::get;
use axum::Router;
use pooltime::fleet::proto::{FleetSession, MachineInfo, SessionInfo, SessionState, Snapshot};
use tokio::sync::broadcast;

use crate::view_ends::View;

/// A fleet server whose lists are what `lists` is sent.
pub(crate) async fn fleet(first: Snapshot, lists: broadcast::Sender<Snapshot>) -> String {
    fn event(s: &Snapshot) -> String {
        format!(
            "event: snapshot\ndata: {}\n\n",
            serde_json::to_string(s).unwrap()
        )
    }
    let events = move || async move {
        use futures_util::StreamExt;
        let rx = lists.subscribe();
        let later = futures_util::stream::unfold(rx, |mut rx| async move {
            let s = rx.recv().await.ok()?;
            Some((Ok::<_, std::io::Error>(event(&s)), rx))
        });
        let first = futures_util::stream::once(async move { Ok(event(&first)) });
        axum::body::Body::from_stream(first.chain(later))
    };
    // A session that says it is at the prompt `p-1` asks this.
    let call = serde_json::json!({
        "cwd": "/home/me/shop", "hook_event_name": "PermissionRequest",
        "tool_name": "Bash", "tool_input": {"command": "git push"},
    });
    let asks = pooltime::fleet::prompt::shown(&call, "p-1", 1).unwrap();
    let prompt = move || async move { axum::Json(serde_json::json!({ "prompts": [asks] })) };
    let app = Router::new()
        .route("/fleet/v1/events", get(events))
        .route("/fleet/v1/sessions/{id}/prompt", get(prompt));
    let listener = tokio::net::TcpListener::bind("127.0.0.1:0").await.unwrap();
    let url = format!("http://{}", listener.local_addr().unwrap());
    tokio::spawn(async move { axum::serve(listener, app).await });
    url
}

pub(crate) fn session(machine: &str, id: &str, claude: &str) -> FleetSession {
    FleetSession {
        machine: machine.into(),
        info: SessionInfo {
            session_id: id.into(),
            job_id: "1a2b3c4d".into(),
            name: format!("the {id}"),
            state: SessionState::Done,
            attach_cmd: Some(claude.into()),
            started_at: Some(1),
            ..Default::default()
        },
        offline_since: None,
        placement: None,
    }
}

/// `n` sessions of an offline machine, pinned ones among them, in an order picked by `seed`.
fn offline(n: u64, seed: u64) -> Vec<FleetSession> {
    let mut x = seed.wrapping_mul(0x9e37_79b9_7f4a_7c15) | 1;
    let mut next = |n: u64| {
        x ^= x << 13;
        x ^= x >> 7;
        x ^= x << 17;
        x % n
    };
    (0..n)
        .map(|i| {
            let mut s = session("mini", &format!("away-{i}"), "claude");
            s.offline_since = Some(1_000);
            s.info.pinned = next(3) == 0;
            s.info.pin_order = s.info.pinned.then(|| next(60) as u32);
            s.info.order = Some(next(1_000));
            s
        })
        .collect()
}

/// The view with a session of its own machine open, what its lists are sent on, and the first.
async fn in_a_session() -> (View, broadcast::Sender<Snapshot>, Snapshot) {
    let home = tempfile::tempdir().unwrap();
    // Stands in for `claude attach`: a prompt, until it is asked out.
    let claude = home.path().join("claude");
    std::fs::write(
        &claude,
        "#!/bin/sh\nstty raw -echo\nprintf '\\033]0;its own\\007\\033[2J\\033[HTHE SESSION\\r\\n'\n\
         i=0; while [ $i -lt 9 ]; do printf 'line %s\\r\\n' $i; i=$((i+1)); done\n\
         head -c 1 >/dev/null\n",
    )
    .unwrap();
    use std::os::unix::fs::PermissionsExt;
    std::fs::set_permissions(&claude, std::fs::Permissions::from_mode(0o755)).unwrap();
    std::fs::create_dir(home.path().join("fleet")).unwrap();
    // The view runs on `desk`, so its sessions open without a connection.
    std::fs::write(
        home.path().join("fleet/agent.toml"),
        "server = \"http://127.0.0.1:1\"\ntoken = \"t\"\nmachine = \"desk\"\ncert = \"c\"\n",
    )
    .unwrap();

    let machine = |name: &str, online| MachineInfo {
        name: name.into(),
        online,
        ..Default::default()
    };
    let up = Snapshot {
        machines: vec![machine("desk", true), machine("mini", true)],
        sessions: vec![session("desk", "job", claude.to_str().unwrap())],
        ..Default::default()
    };
    let (lists, _) = broadcast::channel(1_000);
    let server = fleet(up.clone(), lists.clone()).await;
    let mut v = View::start_in(home, &server);
    v.shows("the job").await;
    v.keys(b"\r");
    v.shows("THE SESSION").await;
    (v, lists, up)
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn leaving_a_session_after_a_machine_was_offline_keeps_the_view_up() {
    let (mut v, lists, up) = in_a_session().await;
    for seed in 0..100 {
        let mut down = up.clone();
        down.machines[1].online = false;
        down.offline_sessions = offline(60, seed);
        lists.send(down).unwrap();
    }
    let mut back = up;
    back.sessions[0].info.name = "the job, later".into();
    lists.send(back).unwrap();
    // They go out to the view behind the session.
    for _ in 0..500 {
        if lists.is_empty() {
            break;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    assert!(lists.is_empty(), "all sent");

    v.keys(b"\x1d");
    v.shows("the job, later").await;
    v.keys(b"\x1a");
    assert!(v.ends().await, "it quit when asked to");
    let log = v.home.path().join("logs/view.log");
    assert!(!log.exists(), "{:?}", std::fs::read_to_string(&log));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn closing_the_terminal_on_an_open_session_is_no_crash() {
    let (mut v, _lists, _) = in_a_session().await;
    drop(v.terminal.take());
    assert!(v.ends().await, "it ends as when it is quit");
    let log = v.home.path().join("logs/view.log");
    assert!(!log.exists(), "{:?}", std::fs::read_to_string(&log));
}

/// A session names the window after itself. Back in the list, that is the view's again, and after it
/// the window has the name it had before.
#[tokio::test(flavor = "multi_thread", worker_threads = 2)]
async fn the_windows_title_is_the_views_again_after_a_session() {
    let (mut v, _lists, _) = in_a_session().await;
    v.keys(b"\x1d");
    v.asks("\x1b]0;pooltime view\x07").await;
    // What is typed while the list comes back is dropped.
    for _ in 0..200 {
        if v.screen.screen().contents().contains("❯ aa") {
            break;
        }
        v.keys(b"a");
        tokio::time::sleep(Duration::from_millis(50)).await;
        v.read();
    }
    v.keys(b"\x1a");
    v.asks("\x1b]0;\x07\x1b[23;0t").await;
}
