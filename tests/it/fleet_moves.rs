//! Moving a session between machines through the fleet server over real TLS on loopback: the
//! server's side, with the test playing both agents.

use pooltime::fleet::proto::{
    CheckFinding, CheckKind, Command as FleetCommand, CommandResult, GitPlan, GitWay,
    MachineReport, MoveEstimate, MoveProgress, MoveSide, MoveStep, MoveSurvey, PackRef,
    QueuedCommand, Snapshot, PROTOCOL_VERSION, VERSION_HEADER,
};
use pooltime::fleet::transcript::TranscriptPage;
use std::time::Duration;

use pooltime::fleet::server::auth::Role;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

use crate::fleet_server::{machine, start_in, Fleet};

const SID: &str = "laptop-s0";

/// The capabilities of an agent that moves sessions today.
const MOVES: [&str; 5] = [
    "move",
    "move_check",
    "move_tree",
    "move_git_ssh",
    "move_resumed",
];

/// A machine that moves sessions (unless `can_move` is false), on a tested Claude Code, with
/// repo `app` and, on the laptop, session [`SID`] working in it.
fn mover(name: &str, can_move: bool) -> MachineReport {
    let mut r = machine(name, &["app"], usize::from(name == "laptop"));
    r.cc_version = Some("2.1.353".into());
    if can_move {
        r.capabilities.extend(MOVES.map(String::from));
    }
    r.capabilities.push("transcript".into());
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
        kept: false,
        git_ask: false,
        git_pushed: None,
    }];
    assert_eq!(f.report(token, &r).await.status(), 200);
}

async fn snapshot(f: &Fleet, view: &str) -> Snapshot {
    serde_json::from_value(get(f, view, "/fleet/v1/sessions").await.1).unwrap()
}

/// Move [`SID`] to `mini-1` and pass its check with nothing found, playing both agents: the
/// move's id, with its start queued for the laptop.
async fn checked_move(f: &Fleet, laptop: &str, mini: &str, view: &str) -> String {
    let (code, out) = ask_move(f, view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
    let id = out["move_id"].as_str().unwrap().to_owned();
    pass_check(f, laptop, mini).await;
    record_until(f, view, &id, |r| r["state"] == "requested").await;
    id
}

/// Answer the source's survey and the target's check with nothing found.
async fn pass_check(f: &Fleet, laptop: &str, mini: &str) {
    let q = next_command(f, laptop).await;
    assert!(
        matches!(q.command, FleetCommand::MoveSurvey { .. }),
        "{:?}",
        q.command
    );
    answer(f, laptop, &q.id, &surveyed(vec![])).await;
    let q = next_command(f, mini).await;
    assert!(
        matches!(q.command, FleetCommand::MoveCheck { .. }),
        "{:?}",
        q.command
    );
    answer(f, mini, &q.id, &checked(vec![])).await;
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

/// A machine that moves sessions but runs a pooltime from before move v2 (no check, whole
/// tree or git over ssh).
fn old_mover(name: &str) -> MachineReport {
    let mut r = mover(name, false);
    r.capabilities.push("move".into());
    r
}

#[tokio::test]
async fn a_peer_too_old_to_move_with_is_refused_naming_it_and_a_check_says_so() {
    // An older target, then an older source.
    for (older, name) in [(false, "mini-1"), (true, "laptop")] {
        let (f, laptop, mini, view) = fleet(true).await;
        if older {
            f.report(&laptop, &old_mover("laptop")).await;
        } else {
            f.report(&mini, &old_mover("mini-1")).await;
        }
        let why = format!("{name} needs a newer pooltime (update the fleet)");
        // A move: refused up front, nothing started.
        let (code, out) = ask_move(&f, &view, "mini-1").await;
        assert_eq!(code, 409, "{out}");
        assert_eq!(out["error"], why.as_str());
        // A check: answered at once with the blocking finding, nobody asked anything.
        let (code, rec) = post(
            &f,
            &view,
            &format!("/fleet/v1/sessions/{SID}/move"),
            Some(json!({"to": "mini-1", "check": true})),
        )
        .await;
        assert_eq!(code, 200, "{rec}");
        assert_eq!(rec["check_only"], true, "{rec}");
        assert_eq!(rec["state"], "failed", "{rec}");
        assert_eq!(rec["findings"][0]["text"], why.as_str(), "{rec}");
        assert_eq!(rec["findings"][0]["blocking"], true, "{rec}");
        assert!(queued(&f, &laptop).await.is_empty());
        assert!(queued(&f, &mini).await.is_empty());
        // Placement never picks it, and says why when nothing else could take the move.
        for to in ["@remote", ""] {
            let (code, out) = ask_move(&f, &view, to).await;
            assert_eq!(code, 409, "{to}: {out}");
            assert_eq!(out["error"], why.as_str(), "{to}");
        }
    }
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
    let (f, laptop, mini, view) = fleet(true).await;
    let (code, out) = ask_move(&f, &view, "@remote").await;
    assert_eq!(code, 202, "{out}");
    assert_eq!(out["to"], "mini-1");
    let id = out["move_id"].as_str().unwrap().to_owned();
    assert!(pooltime::fleet::proto::valid_move_id(&id), "{id}");
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "checking", "{rec}");
    pass_check(&f, &laptop, &mini).await;
    record_until(&f, &view, &id, |r| r["state"] == "requested").await;
    let cmds = commands(&f, &laptop).await;
    assert_eq!(
        cmds,
        vec![FleetCommand::MoveStart {
            move_id: id.clone(),
            session_id: SID.into(),
            to: "mini-1".into(),
            force: false,
            rsync: false,
            tree: true,
            git: Some(GitPlan {
                way: GitWay::Unknown,
                repo: Some("app".into()),
            }),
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
async fn with_no_target_placement_picks_and_an_older_agents_move_deps_is_not_asked_for() {
    let (f, laptop, mini, view) = fleet(true).await;
    // Both machines are older ones that would carry files from outside the checkout.
    for (token, name) in [(&laptop, "laptop"), (&mini, "mini-1")] {
        let mut r = mover(name, true);
        r.capabilities.push("move_deps".into());
        assert_eq!(f.report(token, &r).await.status(), 200);
    }
    let (code, out) = ask_move(&f, &view, "").await;
    assert_eq!(code, 202, "{out}");
    assert_eq!(out["to"], "mini-1", "the only other machine, by load");
    let id = out["move_id"].as_str().unwrap().to_owned();
    pass_check(&f, &laptop, &mini).await;
    record_until(&f, &view, &id, |r| r["state"] == "requested").await;
    assert_eq!(
        commands(&f, &laptop).await,
        vec![FleetCommand::MoveStart {
            move_id: id.clone(),
            session_id: SID.into(),
            to: "mini-1".into(),
            force: false,
            rsync: false,
            tree: true,
            git: Some(GitPlan {
                way: GitWay::Unknown,
                repo: Some("app".into()),
            }),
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
        .extend(["ssh", "move_rsync"].map(String::from));
    r.ssh_host_key = Some(pooltime::fleet::ssh::hostkey::public_from_bytes([3; 32]));
    r.ssh_allow_from = allow_from.iter().map(|a| a.to_string()).collect();
    r
}

async fn start_of(f: &Fleet, laptop: &str, mini: &str, view: &str) -> FleetCommand {
    checked_move(f, laptop, mini, view).await;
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
    let FleetCommand::MoveStart { rsync, .. } = start_of(&f, &laptop, &mini, &view).await else {
        panic!("not a start");
    };
    assert!(rsync);

    // The target takes shells only from another machine: the pack.
    let (f, laptop, mini, view) = fleet(true).await;
    f.report(&laptop, &rsync_mover("laptop", &[])).await;
    f.report(&mini, &rsync_mover("mini-1", &["mini-2"])).await;
    let FleetCommand::MoveStart { rsync, .. } = start_of(&f, &laptop, &mini, &view).await else {
        panic!("not a start");
    };
    assert!(!rsync);

    // An older target (no move_rsync): the pack, and the field is left out for older agents.
    let (f, laptop, mini, view) = fleet(true).await;
    f.report(&laptop, &rsync_mover("laptop", &[])).await;
    let mut old = rsync_mover("mini-1", &[]);
    old.capabilities.retain(|c| c != "move_rsync");
    f.report(&mini, &old).await;
    let start = start_of(&f, &laptop, &mini, &view).await;
    assert!(serde_json::to_value(&start).unwrap().get("rsync").is_none());
}

#[tokio::test]
async fn trust_alone_picks_no_git_way() {
    // Both take shells from each other, but no check said ssh works: not known (the target
    // tries ssh, then the git remote, and the pack carries the commits' bundle).
    for (laptop_from, mini_from) in [(&[][..], &[][..]), (&["mini-2"][..], &["mini-2"][..])] {
        let (f, laptop, mini, view) = fleet(true).await;
        f.report(&laptop, &rsync_mover("laptop", laptop_from)).await;
        f.report(&mini, &rsync_mover("mini-1", mini_from)).await;
        let FleetCommand::MoveStart { git, .. } = start_of(&f, &laptop, &mini, &view).await else {
            panic!("not a start");
        };
        assert_eq!(
            git,
            Some(GitPlan {
                way: GitWay::Unknown,
                repo: Some("app".into())
            })
        );
    }
}

#[tokio::test]
async fn an_abort_before_the_commit_tells_both_sides() {
    let (f, laptop, mini, view) = fleet(true).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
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
    let id = checked_move(&f, &laptop, &mini, &view).await;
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
        kept: false,
        git_ask: false,
        git_pushed: None,
    }];
    assert_eq!(f.report(&laptop, &r).await.status(), 200);
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "aborted", "{rec}");
}

#[tokio::test]
async fn a_full_move_commits_when_the_target_is_prepared() {
    let (f, laptop, mini, view) = fleet(true).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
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
        kept: false,
        git_ask: false,
        git_pushed: None,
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
    let (f, laptop, mini, view) = fleet(true).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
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
        kept: false,
        git_ask: false,
        git_pushed: None,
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
    let (f, laptop, mini, view) = fleet(true).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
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

/// The commands queued for a machine now, with their ids.
async fn queued(f: &Fleet, token: &str) -> Vec<QueuedCommand> {
    f.req("GET", "/fleet/v1/commands?wait=0", Some(token), None)
        .await
        .json()
        .await
        .unwrap()
}

async fn answer(f: &Fleet, token: &str, id: &str, result: &CommandResult) {
    let path = format!("/fleet/v1/commands/{id}/result");
    let r = f.req("POST", &path, Some(token), Some(json!(result))).await;
    assert!(r.status().is_success(), "{}", r.status());
}

/// The one command queued for a machine, once it is there.
async fn next_command(f: &Fleet, token: &str) -> QueuedCommand {
    for _ in 0..100 {
        if let [one] = queued(f, token).await.as_slice() {
            return one.clone();
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("no command came");
}

async fn record_until(f: &Fleet, view: &str, id: &str, ok: impl Fn(&Value) -> bool) -> Value {
    for _ in 0..100 {
        let (_, rec) = get(f, view, &format!("/fleet/v1/moves/{id}")).await;
        if ok(&rec) {
            return rec;
        }
        tokio::time::sleep(std::time::Duration::from_millis(20)).await;
    }
    panic!("the move never got there");
}

fn surveyed(findings: Vec<CheckFinding>) -> CommandResult {
    CommandResult {
        ok: true,
        move_survey: Some(MoveSurvey {
            findings,
            branch: Some("fix".into()),
            worktree: Some("fix".into()),
            estimate: Some(MoveEstimate::default()),
            ..MoveSurvey::default()
        }),
        ..Default::default()
    }
}

fn checked(findings: Vec<CheckFinding>) -> CommandResult {
    CommandResult {
        ok: true,
        move_check: Some(findings),
        ..Default::default()
    }
}

#[tokio::test]
async fn a_target_that_checks_is_asked_before_the_source_is_told() {
    let (f, laptop, mini, view) = fleet(true).await;
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
    let id = out["move_id"].as_str().unwrap().to_owned();
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "checking", "{rec}");

    // The source checks its side first; nothing else is said to it.
    let q = next_command(&f, &laptop).await;
    assert!(
        matches!(&q.command, FleetCommand::MoveSurvey { move_id, .. } if *move_id == id),
        "{:?}",
        q.command
    );
    answer(&f, &laptop, &q.id, &surveyed(vec![])).await;
    // Then the target, with what the source found.
    let q = next_command(&f, &mini).await;
    let FleetCommand::MoveCheck { survey, repo, .. } = &q.command else {
        panic!("{:?}", q.command)
    };
    assert_eq!(survey.as_ref().unwrap().worktree.as_deref(), Some("fix"));
    assert_eq!(repo.as_deref(), Some("app"));
    let note = CheckFinding::note(
        CheckKind::Destination,
        "a new worktree .claude/worktrees/fix",
    );
    answer(&f, &mini, &q.id, &checked(vec![note])).await;
    // Passed: the source is told to start.
    let q = next_command(&f, &laptop).await;
    assert!(
        matches!(q.command, FleetCommand::MoveStart { .. }),
        "{:?}",
        q.command
    );
    let rec = record_until(&f, &view, &id, |r| r["state"] == "requested").await;
    assert_eq!(rec["findings"][0]["kind"], "destination", "{rec}");
}

/// A caller that gives up on a check aborts the move only while it is still checking: a check
/// that passed meanwhile is a move under way, left to go on.
#[tokio::test]
async fn giving_up_on_a_check_aborts_only_a_move_still_checking() {
    let (f, laptop, mini, view) = fleet(true).await;
    // Still checking: aborted, and nobody is told anything (nothing was done).
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
    let id = out["move_id"].as_str().unwrap().to_owned();
    let q = next_command(&f, &laptop).await;
    assert!(matches!(q.command, FleetCommand::MoveSurvey { .. }));
    let path = format!("/fleet/v1/moves/{id}/cancel-check");
    let (code, rec) = post(&f, &view, &path, None).await;
    assert_eq!(code, 200, "{rec}");
    assert_eq!(rec["state"], "aborted", "{rec}");
    // The survey answered late changes nothing.
    answer(&f, &laptop, &q.id, &surveyed(vec![])).await;
    assert!(queued(&f, &mini).await.is_empty());
    assert!(queued(&f, &laptop).await.is_empty());
    let (_, rec) = get(&f, &view, &format!("/fleet/v1/moves/{id}")).await;
    assert_eq!(rec["state"], "aborted", "{rec}");

    // Passed before the caller gave up: the move goes on, nothing aborted.
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
    let id = out["move_id"].as_str().unwrap().to_owned();
    let q = next_command(&f, &laptop).await;
    answer(&f, &laptop, &q.id, &surveyed(vec![])).await;
    let q = next_command(&f, &mini).await;
    answer(&f, &mini, &q.id, &checked(vec![])).await;
    let q = next_command(&f, &laptop).await;
    assert!(
        matches!(q.command, FleetCommand::MoveStart { .. }),
        "{:?}",
        q.command
    );
    record_until(&f, &view, &id, |r| r["state"] == "requested").await;
    let path = format!("/fleet/v1/moves/{id}/cancel-check");
    let (code, rec) = post(&f, &view, &path, None).await;
    assert_eq!(code, 200, "{rec}");
    assert_eq!(rec["state"], "requested", "{rec}");
    assert!(queued(&f, &laptop).await.is_empty(), "no abort");
    assert!(queued(&f, &mini).await.is_empty(), "no abort");
    // Unknown moves, and machines, are refused.
    let (code, _) = post(
        &f,
        &view,
        "/fleet/v1/moves/m0000000000000000/cancel-check",
        None,
    )
    .await;
    assert_eq!(code, 404);
    let (code, _) = post(&f, &laptop, &path, None).await;
    assert_eq!(code, 403);
}

#[tokio::test]
async fn a_blocking_finding_ends_the_move_and_the_source_is_never_told() {
    let (f, laptop, mini, view) = fleet(true).await;
    let (_, out) = ask_move(&f, &view, "mini-1").await;
    let id = out["move_id"].as_str().unwrap().to_owned();
    let q = next_command(&f, &laptop).await;
    answer(&f, &laptop, &q.id, &surveyed(vec![])).await;
    let q = next_command(&f, &mini).await;
    let full = CheckFinding::block(CheckKind::Disk, "mini-1 has 1.0 GiB free");
    answer(&f, &mini, &q.id, &checked(vec![full])).await;
    let rec = record_until(&f, &view, &id, |r| r["state"] == "failed").await;
    assert_eq!(
        rec["error"], "the move can't go ahead: mini-1 has 1.0 GiB free",
        "{rec}"
    );
    tokio::time::sleep(std::time::Duration::from_millis(100)).await;
    assert!(queued(&f, &laptop).await.is_empty(), "no start, no abort");
    assert!(queued(&f, &mini).await.is_empty());
    // The session is free to move again.
    let (code, out) = ask_move(&f, &view, "mini-1").await;
    assert_eq!(code, 202, "{out}");
}

#[tokio::test]
async fn a_dry_run_answers_the_findings() {
    let (f, laptop, mini, view) = fleet(true).await;
    let ask_check = || async {
        post(
            &f,
            &view,
            &format!("/fleet/v1/sessions/{SID}/move"),
            Some(json!({"to": "mini-1", "check": true})),
        )
        .await
    };
    let agents = async {
        let q = next_command(&f, &laptop).await;
        answer(&f, &laptop, &q.id, &surveyed(vec![])).await;
        let q = next_command(&f, &mini).await;
        let FleetCommand::MoveCheck { survey, .. } = &q.command else {
            panic!("{:?}", q.command)
        };
        assert!(survey.is_some());
        let note = CheckFinding::note(CheckKind::Destination, "a new worktree");
        answer(&f, &mini, &q.id, &checked(vec![note])).await;
    };
    let ((code, rec), ()) = tokio::join!(ask_check(), agents);
    assert_eq!(code, 200, "{rec}");
    assert_eq!(rec["state"], "done", "{rec}");
    assert_eq!(rec["check_only"], true);
    assert_eq!(rec["findings"][0]["text"], "a new worktree", "{rec}");
    // No start went to the source, and the session's row never showed it.
    assert!(queued(&f, &laptop).await.is_empty());
    let snap = snapshot(&f, &view).await;
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == SID)
        .unwrap();
    assert!(row.info.moving.is_none());
    assert!(snap.server_capabilities.iter().any(|c| c == "move_check"));
}

/// A view's live transcript of [`SID`].
struct View {
    body: futures_util::stream::BoxStream<'static, reqwest::Result<bytes::Bytes>>,
}

impl View {
    /// The next event's text; `None` once the server ends the stream.
    async fn next(&mut self) -> Option<String> {
        use futures_util::StreamExt;
        loop {
            let chunk = tokio::time::timeout(Duration::from_secs(10), self.body.next())
                .await
                .expect("an event, or the end of the stream")?
                .unwrap();
            // The end of a body can come with an empty chunk before it.
            if !chunk.is_empty() {
                return Some(String::from_utf8(chunk.to_vec()).unwrap());
            }
        }
    }

    /// Nothing comes and the stream doesn't end for a while (longer than the server takes to
    /// see where a session is).
    async fn stays_open(&mut self) {
        use futures_util::StreamExt;
        let got = tokio::time::timeout(Duration::from_millis(2500), self.body.next()).await;
        assert!(got.is_err(), "{got:?}");
    }
}

/// Open the transcript of [`SID`] (from `after` on), answering as `machine`, which must hold
/// it: its page ends at `end`, and the watch from there is taken.
async fn watch(f: &Fleet, view: &str, machine: &str, after: Option<u64>, end: u64) -> View {
    use futures_util::StreamExt;
    let query = after.map_or(String::new(), |a| format!("?after={a}"));
    let path = format!("/fleet/v1/sessions/{SID}/transcript{query}");
    let page = CommandResult {
        ok: true,
        transcript: Some(TranscriptPage {
            after: end,
            ..Default::default()
        }),
        ..Default::default()
    };
    let (resp, ()) = tokio::join!(f.req("GET", &path, Some(view), None), async {
        let q = next_command(f, machine).await;
        assert!(
            matches!(&q.command, FleetCommand::Transcript { after: a, .. } if *a == after),
            "{:?}",
            q.command
        );
        answer(f, machine, &q.id, &page).await;
    });
    assert_eq!(resp.status(), 200);
    let mut seen = View {
        body: resp.bytes_stream().boxed(),
    };
    assert!(seen.next().await.unwrap().starts_with("event: history\n"));
    let q = next_command(f, machine).await;
    assert!(
        matches!(&q.command, FleetCommand::TranscriptWatch { after: a, .. } if *a == end),
        "{:?}",
        q.command
    );
    let done = CommandResult {
        ok: true,
        ..Default::default()
    };
    answer(f, machine, &q.id, &done).await;
    seen
}

/// `machine` posts new entries of [`SID`], ending at `after`.
async fn posts(f: &Fleet, machine: &str, after: u64) {
    let path = format!("/fleet/v1/transcript/{SID}");
    let push = json!({"entries": [], "after": after});
    assert_eq!(post(f, machine, &path, Some(push)).await.0, 204);
}

/// The target reports it has everything: the server commits the move to it.
async fn commit(f: &Fleet, laptop: &str, mini: &str, id: &str) {
    let pack = b"pack bytes".to_vec();
    let sha = hex::encode(Sha256::digest(&pack));
    let body = json!({"name": "pack.tar", "size": pack.len(), "sha256": sha});
    let path = format!("/fleet/v1/moves/{id}/pack");
    let (code, st) = post(f, laptop, &path, Some(body)).await;
    assert_eq!(code, 200, "{st}");
    let upload = st["upload_id"].as_str().unwrap().to_owned();
    let r = f
        .client
        .put(format!("{}/fleet/v1/uploads/{upload}/chunks/0", f.base))
        .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
        .bearer_auth(laptop)
        .body(pack.clone())
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 204);
    let finish = format!("{path}/{upload}/finish");
    assert_eq!(post(f, laptop, &finish, None).await.0, 200);
    let pack_ref = PackRef {
        upload_id: upload,
        size: pack.len() as u64,
        sha256: sha,
    };
    let (source, target) = (MoveSide::Source, MoveSide::Target);
    let step = MoveStep::Uploaded;
    report_step(f, laptop, "laptop", id, source, step, Some(pack_ref)).await;
    commands(f, mini).await;
    let step = MoveStep::Prepared;
    report_step(f, mini, "mini-1", id, target, step, None).await;
    commands(f, mini).await;
}

/// The target lists the session: it was resumed there.
async fn resumed_on_target(f: &Fleet, mini: &str, id: &str) {
    let mut r = mover("mini-1", true);
    r.sessions = mover("laptop", true).sessions;
    r.moves = vec![MoveProgress {
        move_id: id.into(),
        session_id: SID.into(),
        side: MoveSide::Target,
        step: MoveStep::Running,
        detail: None,
        error: None,
        pack: None,
        skipped: Vec::new(),
        started_job: true,
        kept: false,
        git_ask: false,
        git_pushed: None,
    }];
    assert_eq!(f.report(mini, &r).await.status(), 200);
}

#[tokio::test]
async fn a_transcript_stream_ends_once_the_session_runs_on_another_machine() {
    let (f, laptop, mini, view) = fleet(true).await;
    let mut seen = watch(&f, &view, &laptop, None, 100).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
    commands(&f, &laptop).await;
    commit(&f, &laptop, &mini, &id).await;
    // Committed, but the target hasn't resumed it: reconnecting would find nothing there yet.
    seen.stays_open().await;
    resumed_on_target(&f, &mini, &id).await;
    assert_eq!(seen.next().await, None, "the old machine's stream ends");

    // The view connects again from where it was, and now hears the new machine.
    commands(&f, &mini).await;
    let mut again = watch(&f, &view, &mini, Some(100), 150).await;
    posts(&f, &mini, 200).await;
    assert!(again.next().await.unwrap().contains("\"after\":200"));
}

#[tokio::test]
async fn what_the_new_machine_posts_is_not_sent_on_a_stream_of_the_old_one() {
    let (f, laptop, mini, view) = fleet(true).await;
    let mut seen = watch(&f, &view, &laptop, None, 100).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
    commands(&f, &laptop).await;
    commit(&f, &laptop, &mini, &id).await;
    // Another view has the new machine posting from further on: taking this, the old view
    // would reconnect from 900 and never get what lies between.
    posts(&f, &mini, 900).await;
    assert_eq!(seen.next().await, None);
}

#[tokio::test]
async fn a_transcript_stream_stays_through_a_move_that_fails() {
    let (f, laptop, mini, view) = fleet(true).await;
    let mut seen = watch(&f, &view, &laptop, None, 100).await;
    let id = checked_move(&f, &laptop, &mini, &view).await;
    commands(&f, &laptop).await;
    let (source, step) = (MoveSide::Source, MoveStep::Aborted);
    report_step(&f, &laptop, "laptop", &id, source, step, None).await;
    seen.stays_open().await;
    posts(&f, &laptop, 200).await;
    assert!(seen.next().await.unwrap().contains("\"after\":200"));
}

#[tokio::test]
async fn a_transcript_stream_stays_when_no_machine_lists_the_session() {
    let (f, laptop, _mini, view) = fleet(true).await;
    let mut seen = watch(&f, &view, &laptop, None, 100).await;
    let mut gone = mover("laptop", true);
    gone.sessions.clear();
    assert_eq!(f.report(&laptop, &gone).await.status(), 200);
    // Ended, the view would be told it isn't found, and stop trying for good.
    seen.stays_open().await;
}

#[tokio::test]
async fn a_conversation_asked_for_between_two_machines_is_asked_for_again() {
    let (f, laptop, _mini, view) = fleet(true).await;
    let mut between = mover("laptop", true);
    between.sessions.clear();
    assert_eq!(f.report(&laptop, &between).await.status(), 200);
    let path = format!("/fleet/v1/sessions/{SID}/transcript");
    // 404, 405 and 409 tell the app that conversations can't be read here at all: it says to
    // update pooltime and asks no more, for as long as the screen is open.
    let (code, out) = get(&f, &view, &path).await;
    assert_eq!(code, 503, "{out}");
    // A machine that really is too old is still told apart.
    let mut old = mover("laptop", true);
    old.capabilities.retain(|c| c != "transcript");
    assert_eq!(f.report(&laptop, &old).await.status(), 200);
    assert_eq!(get(&f, &view, &path).await.0, 409);
}

#[tokio::test]
async fn a_conversation_on_an_offline_machine_is_still_said_to_be_so() {
    let f = crate::fleet_server::start(Settings {
        stale_after: std::time::Duration::from_millis(200),
        ..Settings::default()
    })
    .await;
    let laptop = f.join(Role::Machine, "laptop").await;
    let view = f.join(Role::View, "phone").await;
    assert_eq!(
        f.report(&laptop, &mover("laptop", true)).await.status(),
        200
    );
    crate::support::eventually("the laptop to be offline", async || {
        !snapshot(&f, &view).await.offline_sessions.is_empty()
    })
    .await;
    // The app knows this by the 404 and these words, and waits for the machine.
    let path = format!("/fleet/v1/sessions/{SID}/transcript");
    let (code, out) = get(&f, &view, &path).await;
    assert_eq!(code, 404, "{out}");
    assert!(
        out["error"].as_str().unwrap().contains(" is offline"),
        "{out}"
    );
}
