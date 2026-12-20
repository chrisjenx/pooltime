//! Moving a session between machines through the fleet server over real TLS on loopback: the
//! server's side, with the test playing both agents.

use pooltime::fleet::proto::{
    Command as FleetCommand, MachineReport, MoveProgress, MoveSide, MoveStep, PackRef,
    QueuedCommand, Snapshot, PROTOCOL_VERSION, VERSION_HEADER,
};
use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::fleet_server::{machine, start_in, Fleet};

const SID: &str = "laptop-s0";

/// A machine with the `move` capability (unless `can_move` is false), on a tested Claude Code,
/// with repo `app` and, on the laptop, session [`SID`] working in it.
fn mover(name: &str, can_move: bool) -> MachineReport {
    let mut r = machine(name, &["app"], usize::from(name == "laptop"));
    r.cc_version = Some("2.1.353".into());
    if can_move {
        r.capabilities.push("move".into());
    }
    for s in &mut r.sessions {
        s.project = "acme/app".into();
        s.cwd = "/r/app/.claude/worktrees/fix".into();
        s.project_dir = "/r/app".into();
    }
    r
}

/// A server taking uploads, machines `laptop` (holding [`SID`]) and `mini-1`, and a view.
/// Tokens: (laptop, mini, view).
async fn fleet(mini_moves: bool) -> (Fleet, String, String, String) {
    let f = start_in(|dir| Settings {
        uploads: Some(UploadSettings::under(dir.join("uploads"))),
        ..Settings::default()
    })
    .await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let mini = f.join(Role::Machine, "mini-1").await;
    let view = f.join(Role::View, "phone").await;
    assert_eq!(
        f.report(&laptop, &mover("laptop", true)).await.status(),
        200
    );
    assert_eq!(
        f.report(&mini, &mover("mini-1", mini_moves)).await.status(),
        200
    );
    (f, laptop, mini, view)
}

async fn ask_move(f: &Fleet, view: &str, to: &str) -> (u16, Value) {
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/sessions/{SID}/move"),
            Some(view),
            Some(json!({"to": to})),
        )
        .await;
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn get(f: &Fleet, token: &str, path: &str) -> (u16, Value) {
    let r = f.req("GET", path, Some(token), None).await;
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

async fn post(f: &Fleet, token: &str, path: &str, body: Option<Value>) -> (u16, Value) {
    let r = f.req("POST", path, Some(token), body).await;
    (r.status().as_u16(), r.json().await.unwrap_or(Value::Null))
}

/// The commands queued for a machine now (as an older agent polls: each once).
async fn commands(f: &Fleet, token: &str) -> Vec<FleetCommand> {
    let cmds: Vec<QueuedCommand> = f
        .req("GET", "/fleet/v1/commands?wait=0", Some(token), None)
        .await
        .json()
        .await
        .unwrap();
    cmds.into_iter().map(|q| q.command).collect()
}

/// `name`'s report with its side of move `id` at `step`.
async fn report_step(
    f: &Fleet,
    token: &str,
    name: &str,
    id: &str,
    side: MoveSide,
    step: MoveStep,
    pack: Option<PackRef>,
) {
    let mut r = mover(name, true);
    r.moves = vec![MoveProgress {
        move_id: id.into(),
        session_id: SID.into(),
        side,
        step,
        detail: None,
        error: None,
        pack,
        skipped: Vec::new(),
        started_job: step == MoveStep::Running,
    }];
    assert_eq!(f.report(token, &r).await.status(), 200);
}

async fn snapshot(f: &Fleet, view: &str) -> Snapshot {
    serde_json::from_value(get(f, view, "/fleet/v1/sessions").await.1).unwrap()
}

#[tokio::test]
async fn move_refused_to_same_machine() {
    let (f, _, _, view) = fleet(true).await;
    let (code, out) = ask_move(&f, &view, "laptop").await;
    assert_eq!(code, 409, "{out}");
    assert_eq!(out["error"], "the session is already on laptop");
    let (code, out) = ask_move(&f, &view, "nowhere").await;
    assert_eq!(code, 404, "{out}");
    // No machine is tagged local.
    let (code, out) = ask_move(&f, &view, "@local").await;
    assert_eq!(code, 409, "{out}");
}

#[tokio::test]
async fn move_refused_without_capability() {
    let (f, _, _, view) = fleet(false).await;
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 409, "{out}");
    assert_eq!(
        out["error"],
        "machine mini-1's agent can't move sessions (update pooltime there)"
    );
}

#[tokio::test]
async fn move_refused_to_an_older_claude_code_unless_forced() {
    let (f, _, mini, view) = fleet(true).await;
    let mut old = mover("mini-1", true);
    old.cc_version = Some("2.1.350".into());
    f.report(&mini, &old).await;
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 409, "{out}");
    assert!(
        out["error"].as_str().unwrap().contains("older than"),
        "{out}"
    );
    let (code, out) = post(
        &f,
        &view,
        &format!("/fleet/v1/sessions/{SID}/move"),
        Some(json!({"to": "mini-1", "force": true})),
    )
    .await;
    assert_eq!(code, 202, "{out}");
}

#[tokio::test]
async fn move_refused_where_the_profile_is_not_served() {
    let (f, laptop, _, view) = fleet(true).await;
    let mut work = mover("laptop", true);
    work.sessions[0].profile = Some("claude-work".into());
    f.report(&laptop, &work).await;
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 409, "{out}");
    assert_eq!(
        out["error"],
        "machine mini-1 does not serve the session's profile claude-work"
    );
}

#[tokio::test]
async fn move_returns_202_with_id() {
    let (f, laptop, _, view) = fleet(true).await;
    let (code, out) = ask_move(&f, &view, "@remote").await;
    assert_eq!(code, 202, "{out}");
    assert_eq!(out["to"], "mini-1");
    let id = out["move_id"].as_str().unwrap().to_owned();
    assert!(pooltime::fleet::proto::valid_move_id(&id), "{id}");
    let cmds = commands(&f, &laptop).await;
    assert_eq!(
        cmds,
        vec![FleetCommand::MoveStart {
            move_id: id.clone(),
            session_id: SID.into(),
            to: "mini-1".into(),
            force: false,
            deps: false,
            rsync: false,
        }]
    );
    let (code, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(code, 200);
    assert_eq!(rec["state"], "requested");
    assert_eq!(
        (rec["from"].as_str(), rec["to"].as_str()),
        (Some("laptop"), Some("mini-1"))
    );
    let snap = snapshot(&f, &view).await;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SID)
        .unwrap();
    assert_eq!(row.machine, "laptop");
    let moving = row.info.moving.as_ref().unwrap();
    assert_eq!(
        (moving.to.as_str(), moving.step),
        ("mini-1", MoveStep::Requested)
    );
    assert!(snap.server_capabilities.iter().any(|c| c == "move"));
    // One move at a time.
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 409, "{out}");
    assert_eq!(out["error"], "the session is already being moved to mini-1");
    assert_eq!(
        get(&f, &view, "/fleet/v1/moves/m0000000000000000").await.0,
        404
    );
}

#[tokio::test]
async fn with_no_target_placement_picks_and_dependencies_go_when_both_ends_carry_them() {
    let (f, laptop, mini, view) = fleet(true).await;
    // Both machines carry dependencies.
    for (token, name) in [(&laptop, "laptop"), (&mini, "mini-1")] {
        let mut r = mover(name, true);
        r.capabilities.push("move_deps".into());
        assert_eq!(f.report(token, &r).await.status(), 200);
    }
    let (code, out) = ask_move(&f, &view, "").await;
    assert_eq!(code, 202, "{out}");
    assert_eq!(out["to"], "mini-1", "the only other machine, by load");
    let id = out["move_id"].as_str().unwrap().to_owned();
    assert_eq!(
        commands(&f, &laptop).await,
        vec![FleetCommand::MoveStart {
            move_id: id.clone(),
            session_id: SID.into(),
            to: "mini-1".into(),
            force: false,
            deps: true,
            rsync: false,
        }]
    );
    // No `to` at all works the same.
    let r = f
        .req(
            "POST",
            &format!("/fleet/v1/sessions/{SID}/move"),
            Some(&view),
            Some(json!({})),
        )
        .await;
    assert_eq!(r.status().as_u16(), 409, "a move is under way already");
}

/// `machine` able to copy a move's files with rsync over fleet SSH (taking shells from
/// `allow_from`, everyone when empty).
fn rsync_mover(name: &str, allow_from: &[&str]) -> MachineReport {
    let mut r = mover(name, true);
    r.capabilities
        .extend(["move_deps", "ssh", "move_rsync"].map(String::from));
    r.ssh_host_key = Some(pooltime::fleet::ssh::hostkey::public_from_bytes([3; 32]));
    r.ssh_allow_from = allow_from.iter().map(|a| a.to_string()).collect();
    r
}

async fn start_of(f: &Fleet, laptop: &str, view: &str) -> FleetCommand {
    let (code, out) = ask_move(f, view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
    let mut cmds = commands(f, laptop).await;
    assert_eq!(cmds.len(), 1, "{cmds:?}");
    cmds.remove(0)
}

#[tokio::test]
async fn files_go_with_rsync_only_when_both_ends_can_and_the_target_takes_shells_from_the_source() {
    // Both can, and the target takes shells from everyone: asked for.
    let (f, laptop, mini, view) = fleet(true).await;
    f.report(&laptop, &rsync_mover("laptop", &[])).await;
    f.report(&mini, &rsync_mover("mini-1", &[])).await;
    let FleetCommand::MoveStart { rsync, deps, .. } = start_of(&f, &laptop, &view).await else {
        panic!("not a start");
    };
    assert!(rsync && deps);

    // The target takes shells only from another machine: the pack.
    let (f, laptop, mini, view) = fleet(true).await;
    f.report(&laptop, &rsync_mover("laptop", &[])).await;
    f.report(&mini, &rsync_mover("mini-1", &["mini-2"])).await;
    let FleetCommand::MoveStart { rsync, .. } = start_of(&f, &laptop, &view).await else {
        panic!("not a start");
    };
    assert!(!rsync);

    // An older target (no move_rsync): the pack, and the field is left out for older agents.
    let (f, laptop, mini, view) = fleet(true).await;
    f.report(&laptop, &rsync_mover("laptop", &[])).await;
    let mut old = rsync_mover("mini-1", &[]);
    old.capabilities.retain(|c| c != "move_rsync");
    f.report(&mini, &old).await;
    let start = start_of(&f, &laptop, &view).await;
    assert!(serde_json::to_value(&start).unwrap().get("rsync").is_none());
}

#[tokio::test]
async fn an_abort_before_the_commit_tells_both_sides() {
    let (f, laptop, mini, view) = fleet(true).await;
    let id = ask_move(&f, &view, "mini-1").await.1["move_id"]
        .as_str()
        .unwrap()
        .to_owned();
    commands(&f, &laptop).await;
    let (code, rec) = post(&f, &view, &format!("/fleet/v1/moves/{id}/abort"), None).await;
    assert_eq!(code, 200, "{rec}");
    assert_eq!(rec["state"], "aborting");
    let abort = FleetCommand::MoveAbort {
        move_id: id.clone(),
        reason: None,
    };
    assert_eq!(commands(&f, &laptop).await, vec![abort.clone()]);
    assert_eq!(commands(&f, &mini).await, vec![abort]);
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Aborted,
        None,
    )
    .await;
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "aborted");
    let (code, out) = post(&f, &view, &format!("/fleet/v1/moves/{id}/abort"), None).await;
    assert_eq!(code, 409, "{out}");
    // Over: the session may move again.
    assert_eq!(ask_move(&f, &view, "mini-1").await.0, 202);
}

#[tokio::test]
async fn an_abort_the_source_never_heard_of_ends_by_move_id() {
    let (f, laptop, mini, view) = fleet(true).await;
    let id = ask_move(&f, &view, "mini-1").await.1["move_id"]
        .as_str()
        .unwrap()
        .to_owned();
    // The start never reached the laptop.
    commands(&f, &laptop).await;
    post(&f, &view, &format!("/fleet/v1/moves/{id}/abort"), None).await;
    commands(&f, &mini).await;
    // Its agent kept the abort without knowing the session or its side.
    let mut r = mover("laptop", true);
    r.moves = vec![MoveProgress {
        move_id: id.clone(),
        session_id: String::new(),
        side: MoveSide::Unknown,
        step: MoveStep::Aborted,
        detail: None,
        error: None,
        pack: None,
        skipped: Vec::new(),
        started_job: false,
    }];
    assert_eq!(f.report(&laptop, &r).await.status(), 200);
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "aborted", "{rec}");
}

#[tokio::test]
async fn a_full_move_commits_when_the_target_is_prepared() {
    let (f, laptop, mini, view) = fleet(true).await;
    let id = ask_move(&f, &view, "mini-1").await.1["move_id"]
        .as_str()
        .unwrap()
        .to_owned();
    commands(&f, &laptop).await;
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Packing,
        None,
    )
    .await;

    // The source uploads its pack: only it may.
    let pack: Vec<u8> = (0..1000u32).map(|i| (i % 251) as u8).collect();
    let sha = hex::encode(Sha256::digest(&pack));
    let body = json!({"name": "pack.tar", "size": pack.len(), "sha256": sha});
    let path = format!("/fleet/v1/moves/{id}/pack");
    assert_eq!(post(&f, &mini, &path, Some(body.clone())).await.0, 403);
    assert_eq!(post(&f, &view, &path, Some(body.clone())).await.0, 403);
    let (code, st) = post(&f, &laptop, &path, Some(body)).await;
    assert_eq!(code, 200, "{st}");
    let upload = st["upload_id"].as_str().unwrap().to_owned();
    let pack_ref = PackRef {
        upload_id: upload.clone(),
        size: pack.len() as u64,
        sha256: sha,
    };
    // Reported uploaded before the pack is complete: not yet.
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Uploaded,
        Some(pack_ref.clone()),
    )
    .await;
    assert!(commands(&f, &mini).await.is_empty());
    let r = f
        .client
        .put(format!("{}/fleet/v1/uploads/{upload}/chunks/0", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&laptop)
        .body(pack.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    let (code, st) = post(&f, &laptop, &format!("{path}/{upload}/finish"), None).await;
    assert_eq!(code, 200, "{st}");
    assert_eq!(st["state"], "complete");
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Uploaded,
        Some(pack_ref.clone()),
    )
    .await;
    assert_eq!(
        commands(&f, &mini).await,
        vec![FleetCommand::MoveUnpack {
            move_id: id.clone(),
            session_id: SID.into(),
            from: "laptop".into(),
            pack: pack_ref,
            name: "job 0".into(),
            model: None,
            profile: None,
            repo: Some("app".into()),
            clone: None,
        }]
    );
    let content = format!("/fleet/v1/uploads/{upload}/content");
    assert_eq!(
        f.req("GET", &content, Some(&mini), None).await.status(),
        200
    );

    // Prepared: the commit. The target holds the session from now on, the pack goes.
    report_step(
        &f,
        &mini,
        "mini-1",
        &id,
        MoveSide::Target,
        MoveStep::Prepared,
        None,
    )
    .await;
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "committed", "{rec}");
    assert!(rec["committed_at"].is_string());
    assert_eq!(
        commands(&f, &mini).await,
        vec![FleetCommand::MoveGo {
            move_id: id.clone()
        }]
    );
    assert_eq!(
        f.req("GET", &content, Some(&mini), None).await.status(),
        404
    );
    let snap = snapshot(&f, &view).await;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SID)
        .unwrap();
    assert_eq!(row.machine, "mini-1", "the laptop still lists it, stopped");
    assert_eq!(row.info.moved_from.as_deref(), Some("laptop"));
    let (code, out) = post(&f, &view, &format!("/fleet/v1/moves/{id}/abort"), None).await;
    assert_eq!((code, out["error"].as_str()), (409, Some("already moved")));

    // Running there: the source cleans up, then it is done.
    let mut running = mover("mini-1", true);
    running.sessions = mover("laptop", true).sessions;
    running.moves = vec![MoveProgress {
        move_id: id.clone(),
        session_id: SID.into(),
        side: MoveSide::Target,
        step: MoveStep::Running,
        detail: None,
        error: None,
        pack: None,
        skipped: Vec::new(),
        started_job: true,
    }];
    f.report(&mini, &running).await;
    assert_eq!(
        commands(&f, &laptop).await,
        vec![FleetCommand::MoveFinish {
            move_id: id.clone()
        }]
    );
    // The target runs it, but a move back to the laptop waits for its cleanup (its stopped job
    // is still there).
    let (code, out) = ask_move(&f, &view, "laptop").await;
    assert_eq!(code, 409, "{out}");
    assert!(
        out["error"]
            .as_str()
            .unwrap()
            .contains("laptop has not cleaned up"),
        "{out}"
    );
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Done,
        None,
    )
    .await;
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "done");
    let (code, out) = ask_move(&f, &view, "laptop").await;
    assert_eq!(code, 202, "{out}");
    let back = out["move_id"].as_str().unwrap().to_owned();
    let snap = snapshot(&f, &view).await;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SID)
        .unwrap();
    assert_eq!(row.machine, "mini-1");
    assert_eq!(row.info.moving.as_ref().unwrap().move_id, back);
    assert_eq!(row.info.moved_from.as_deref(), Some("laptop"));
}

#[tokio::test]
async fn a_failed_move_shows_its_error_on_the_row() {
    let (f, laptop, _, view) = fleet(true).await;
    let id = ask_move(&f, &view, "mini-1").await.1["move_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let mut r = mover("laptop", true);
    r.moves = vec![MoveProgress {
        move_id: id.clone(),
        session_id: SID.into(),
        side: MoveSide::Source,
        step: MoveStep::Failed,
        detail: None,
        error: Some("the pack is too big".into()),
        pack: None,
        skipped: Vec::new(),
        started_job: false,
    }];
    f.report(&laptop, &r).await;
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Aborted,
        None,
    )
    .await;
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "aborted");
    let snap = snapshot(&f, &view).await;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SID)
        .unwrap();
    let moving = row.info.moving.as_ref().unwrap();
    assert_eq!(moving.step, MoveStep::Aborted);
    assert_eq!(moving.error.as_deref(), Some("the pack is too big"));
}

#[tokio::test]
async fn a_second_pack_is_refused_once_one_is_in() {
    let (f, laptop, _, view) = fleet(true).await;
    let id = ask_move(&f, &view, "mini-1").await.1["move_id"]
        .as_str()
        .unwrap()
        .to_owned();
    let pack = b"pack bytes".to_vec();
    let sha = hex::encode(Sha256::digest(&pack));
    let body = json!({"name": "pack.tar", "size": pack.len(), "sha256": sha});
    let path = format!("/fleet/v1/moves/{id}/pack");
    let (code, st) = post(&f, &laptop, &path, Some(body.clone())).await;
    assert_eq!(code, 200, "{st}");
    let upload = st["upload_id"].as_str().unwrap().to_owned();
    let r = f
        .client
        .put(format!("{}/fleet/v1/uploads/{upload}/chunks/0", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(&laptop)
        .body(pack.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    assert_eq!(
        post(&f, &laptop, &format!("{path}/{upload}/finish"), None)
            .await
            .0,
        200
    );
    let pack_ref = PackRef {
        upload_id: upload,
        size: pack.len() as u64,
        sha256: sha,
    };
    report_step(
        &f,
        &laptop,
        "laptop",
        &id,
        MoveSide::Source,
        MoveStep::Uploaded,
        Some(pack_ref),
    )
    .await;
    let (code, out) = post(&f, &laptop, &path, Some(body)).await;
    assert_eq!(code, 409, "{out}");
    assert_eq!(out["error"], "the move's pack is already uploaded");
}
