//! The phone app's protocol fixtures (`apps/mobile/core/src/commonTest/fixtures/`), built from
//! the real Rust types so the Kotlin models and these cannot drift: change a type here and this
//! test fails until the fixtures (and the Kotlin parsing tests) are updated.
//! `UPDATE_MOBILE_FIXTURES=1 cargo test --test it mobile_fixtures::` rewrites them.
//! Placeholder data only (public repo).

use std::path::PathBuf;

use pooltime::fleet::proto::{
    capability, model_change, Activity, ActivityKind, CommandInfo, CommandResult, FlagSource,
    FleetSession, Load, MachineInfo, MachineRole, ModelInfo, NeedsYou, NotResumed, PendingModel,
    Placement, PrBadge, PrInfo, ProfileInfo, Repo, Resources, RestartResult, RolloutStatus,
    SessionInfo, SessionNews, SessionState, SessionStatus, Snapshot, Starts, UpdateProblem, Usage,
    UsageGroup, WorktreeInfo,
};
use pooltime::fleet::server::auth::{JoinCode, Role};
use serde::Serialize;
use serde_json::{json, Value};
use sha2::{Digest, Sha256};

/// Around when the fixtures' sessions run (Unix ms).
const T: u64 = 1_796_073_776_760;
const MIN: u64 = 60_000;

fn dir() -> PathBuf {
    PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("apps/mobile/core/src/commonTest/fixtures")
}

/// Compare `text` with the fixture `name`, or write it with `UPDATE_MOBILE_FIXTURES=1`.
fn check(name: &str, text: &str) {
    let path = dir().join(name);
    if std::env::var_os("UPDATE_MOBILE_FIXTURES").is_some() {
        std::fs::create_dir_all(dir()).unwrap();
        std::fs::write(&path, text).unwrap();
        return;
    }
    let on_disk = std::fs::read_to_string(&path).unwrap_or_else(|e| {
        panic!(
            "{}: {e}; run UPDATE_MOBILE_FIXTURES=1 cargo test --test it mobile_fixtures::",
            path.display()
        )
    });
    assert!(
        on_disk == text,
        "{name} is out of date with the Rust types: run UPDATE_MOBILE_FIXTURES=1 cargo test \
         --test it mobile_fixtures:: and update the Kotlin models/tests to match"
    );
}

fn pretty(v: &impl Serialize) -> String {
    serde_json::to_string_pretty(v).unwrap() + "\n"
}

fn repo(name: &str, path: &str, project: Option<&str>) -> Repo {
    Repo {
        name: name.into(),
        path: path.into(),
        project: project.map(Into::into),
    }
}

fn command(name: &str, kind: &str, description: &str, repo: Option<&str>) -> CommandInfo {
    CommandInfo {
        name: name.into(),
        kind: kind.into(),
        description: description.into(),
        repo: repo.map(Into::into),
    }
}

fn session(machine: &str, n: u32, name: &str, cwd: &str, state: SessionState) -> FleetSession {
    // Claude Code's job id is the session id's first 8 hex digits.
    let session_id = format!("a1b2{n:04x}-8b4d-4c7a-9e21-5d0b7a9c3f6c");
    FleetSession {
        machine: machine.into(),
        info: SessionInfo {
            job_id: session_id[..8].to_string(),
            session_id,
            name: name.into(),
            cwd: cwd.into(),
            kind: "background".into(),
            state,
            started_at: Some(T - u64::from(n) * 7 * MIN),
            created_at: Some(T - u64::from(n) * 7 * MIN - 2_000),
            ..SessionInfo::default()
        },
        placement: None,
        offline_since: None,
    }
}

/// Why the server put the working session on mini-1.
fn placement() -> Placement {
    Placement {
        machine: "mini-1".into(),
        rule: "least_loaded".into(),
        summary: "mini-1: least loaded · busy 4/6 · load 2.5/10 · 13.4 GB free".into(),
        warning: None,
        weight: 2.0,
        busy: 4.0,
        capacity: 6.0,
        load1: Some(2.5),
        cores: 10,
        mem_free_bytes: Some(14_428_917_186),
        swap_used_mb: Some(0.0),
        mem_pressure: false,
    }
}

fn snapshot() -> Snapshot {
    let mini1 = MachineInfo {
        ssh_open: None,
        restart: Some(RestartResult {
            at: T - 7 * 60 * MIN,
            rebooted: true,
            down_ms: Some(7 * MIN),
            resumed: 3,
            to_come: 0,
            others: 8,
            failed: vec![NotResumed {
                session_id: "a1b20009-8b4d-4c7a-9e21-5d0b7a9c3f6c".into(),
                name: "old spike".into(),
                was: "at a question".into(),
                why: "its folder is gone".into(),
                next: Some("remove it".into()),
            }],
        }),
        update: None,
        location: None,
        name: "mini-1".into(),
        host: "mini-1.local".into(),
        user: "me".into(),
        ssh: None,
        claude_cmd: None,
        cc_version: Some("2.1.0".into()),
        online: true,
        repos: vec![
            repo("app", "/Users/me/src/app", Some("example/app")),
            repo("tools", "/Users/me/src/tools", None),
        ],
        load: Load {
            cores: 10,
            load1: Some(2.5),
            mem_free: Some(0.42),
            swap_used_mb: Some(0.0),
            custom: None,
            mem_pressure: Some(false),
            usage: Some(Usage {
                cores: 5.5,
                secs: 60,
                other_cores: 0.5,
                groups: vec![UsageGroup {
                    kind: "ios simulator".into(),
                    detail: Some("iPhone 17".into()),
                    device: Some("0A1B2C3D-0000-4000-8000-000000000001".into()),
                    project: Some("app".into()),
                    worktree: Some("nav".into()),
                    session: Some("a1b20001-8b4d-4c7a-9e21-5d0b7a9c3f6c".into()),
                    shared_with: vec!["a1b20002-8b4d-4c7a-9e21-5d0b7a9c3f6c".into()],
                    cores: 5.0,
                    mem_bytes: 3 << 30,
                    procs: 40,
                    pid: 4821,
                    age_secs: 2_100,
                    left_behind: true,
                    attached: false,
                    warning: Some("draws on the CPU".into()),
                }],
            }),
            starts: Some(Starts {
                slow: true,
                per_sec: Some(620),
                project: Some("app".into()),
            }),
        },
        capabilities: [
            capability::DISPATCH,
            capability::STOP,
            capability::REMOVE,
            capability::PIN,
            capability::RENAME,
            capability::ORDER,
            capability::REPLY,
            capability::FILES,
            capability::IMAGES,
            capability::PROFILES,
            capability::HOME_FOLDER,
            capability::SESSION_MODEL,
        ]
        .map(String::from)
        .to_vec(),
        resources: Resources {
            disk_use: vec![],
            disk_free_bytes: Some(200 << 30),
            disk_total_bytes: Some(1 << 40),
            mem_total_bytes: Some(32 << 30),
            worktrees: vec![WorktreeInfo {
                repo: "app".into(),
                path: "/Users/me/src/app/.claude/worktrees/fix-login".into(),
                branch: Some("fix-login".into()),
                bytes: Some(48 << 20),
                merged: false,
                dirty: true,
                unpushed: true,
                in_use: true,
                idle_secs: Some(120),
                removable: false,
                ..WorktreeInfo::default()
            }],
            cleaned: Vec::new(),
            reclaimable_bytes: Some(0),
            commands: vec![
                command("deploy", "skill", "Ship the app", Some("app")),
                command("lint-all", "skill", "Lint every package", Some("tools")),
                command("standup", "command", "Summarize yesterday", None),
            ],
            share: None,
            secrets_login: None,
        },
        pooltime_version: Some("1.4.0".into()),
        profiles: vec![
            ProfileInfo {
                id: "claude-personal".into(),
                label: "Personal".into(),
                default: true,
                pooled: true,
                missing: false,
                claude_version: Some("2.1.0".into()),
                commands: vec![command("standup", "command", "Summarize yesterday", None)],
                default_model: Some("opus".into()),
                takes_messages: None,
            },
            ProfileInfo {
                id: "claude-work".into(),
                label: "Work".into(),
                default: false,
                pooled: false,
                missing: false,
                claude_version: Some("2.1.0".into()),
                commands: Vec::new(),
                default_model: None,
                takes_messages: None,
            },
        ],
        capacity: Some(6),
        role: Some(MachineRole::Heavy),
    };
    let mini2 = MachineInfo {
        name: "mini-2".into(),
        host: "mini-2.local".into(),
        user: "me".into(),
        online: false,
        repos: vec![repo("app", "/home/me/app", Some("example/app"))],
        load: Load {
            cores: 8,
            ..Load::default()
        },
        capabilities: vec![capability::DISPATCH.into(), capability::STOP.into()],
        pooltime_version: Some("1.3.2".into()),
        profiles: vec![],
        ..MachineInfo::default()
    };

    let app = "/Users/me/src/app";
    let mut working = session(
        "mini-1",
        1,
        "fix login redirect",
        app,
        SessionState::Working,
    );
    working.info.status = Some(SessionStatus::Busy);
    working.info.detail = Some("Editing src/auth/login.ts".into());
    working.info.activity = Some(Activity {
        kind: ActivityKind::Active,
        label: "working".into(),
        ..Activity::default()
    });
    // Sessions of an agent serving profiles carry theirs; the rest are from older agents.
    working.info.profile = Some("claude-personal".into());
    working.info.profile_label = Some("Personal".into());
    working.info.attach_cmd =
        Some("env CLAUDE_CONFIG_DIR=/Users/me/.claude-personal claude --resume".into());
    working.placement = Some(placement());
    // Picked for this session: Sonnet at high (the profile's default is Opus).
    working.info.model_info = Some(ModelInfo {
        model: Some("claude-sonnet-5-5".into()),
        effort: Some("high".into()),
        model_flag: Some("sonnet".into()),
        effort_flag: Some("high".into()),
        ..ModelInfo::default()
    });

    let mut blocked = session(
        "mini-1",
        2,
        "migrate the database",
        app,
        SessionState::Blocked,
    );
    blocked.info.status = Some(SessionStatus::Waiting);
    blocked.info.waiting_for = Some("input".into());
    blocked.info.needs = Some("Drop the legacy users table? (y/n)".into());
    blocked.info.profile = Some("claude-work".into());
    blocked.info.profile_label = Some("Work".into());
    // A change asked for mid-turn, applied when the turn ends.
    blocked.info.model_info = Some(ModelInfo {
        model: Some("claude-opus-5-5".into()),
        effort: Some("medium".into()),
        model_flag: Some("opus".into()),
        pending: Some(PendingModel {
            model: Some("haiku".into()),
            effort: Some("low".into()),
            since: T - MIN,
            error: None,
        }),
        ..ModelInfo::default()
    });

    let mut done = session("mini-1", 3, "add dark mode", app, SessionState::Done);
    done.info.status = Some(SessionStatus::Idle);
    done.info.finished_at = Some(T - 5 * MIN);
    done.info.pr = Some(PrBadge {
        number: 42,
        url: "https://github.com/example/app/pull/42".into(),
        state: "merged".into(),
    });
    done.info.prs = vec![
        PrInfo {
            number: 42,
            url: "https://github.com/example/app/pull/42".into(),
            title: "Add dark mode".into(),
            state: "merged".into(),
            checks_passed: 6,
            checks_failed: 0,
            checks_pending: 0,
            ..PrInfo::default()
        },
        PrInfo {
            number: 43,
            url: "https://github.com/example/app/pull/43".into(),
            title: "Dark mode: settings toggle".into(),
            state: "open".into(),
            checks_passed: 4,
            checks_failed: 1,
            checks_pending: 1,
            ..PrInfo::default()
        },
    ];
    done.info.cleaned = Some("worktree removed (PR #42 merged)".into());
    // On the profile's default, with the effort fixed by the environment.
    done.info.model_info = Some(ModelInfo {
        model: Some("claude-opus-5-5".into()),
        effort: Some("low".into()),
        model_flag: Some("opus".into()),
        effort_fixed_by: Some("CLAUDE_CODE_EFFORT_LEVEL".into()),
        ..ModelInfo::default()
    });

    let mut failed = session("mini-1", 4, "flaky test hunt", app, SessionState::Failed);
    failed.info.finished_at = Some(T - 12 * MIN);
    failed.info.detail = Some("API error: overloaded".into());

    let mut stopped = session(
        "mini-1",
        5,
        "rename utils",
        "/Users/me/src/tools",
        SessionState::Stopped,
    );
    stopped.info.finished_at = Some(T - 30 * MIN);
    // A session started with no project, in a folder of its own.
    stopped.info.folder_bytes = Some(48 << 20);

    let mut pinned = session("mini-1", 6, "release notes", app, SessionState::Working);
    pinned.info.status = Some(SessionStatus::Busy);
    pinned.info.pinned = true;
    pinned.info.pin_order = Some(0);
    pinned.info.color = Some("blue".into());
    pinned.info.worktree_branch = Some("release-notes".into());
    pinned.info.cwd = "/Users/me/src/app/.claude/worktrees/release-notes".into();

    let mut ordered = session(
        "mini-1",
        7,
        "tidy scripts",
        "/Users/me/src/tools",
        SessionState::Working,
    );
    ordered.info.status = Some(SessionStatus::Idle);
    ordered.info.order = Some(T - 60 * MIN);

    let mut remote = session(
        "mini-2",
        8,
        "port to linux",
        "/home/me/app/server",
        SessionState::Done,
    );
    remote.info.project_dir = "/home/me/app".into();
    remote.info.project = "example/app".into();
    remote.info.finished_at = Some(T - 90 * MIN);

    let mut degraded = session(
        "mini-2",
        9,
        "nightly build",
        "/home/me/app",
        SessionState::Working,
    );
    degraded.info.degraded = true;

    let mut future = session(
        "mini-1",
        10,
        "from a newer agent",
        app,
        SessionState::Working,
    );
    future.info.status = Some(SessionStatus::Busy);
    future
        .info
        .extra
        .insert("future_field".into(), json!({"x": 1}));

    // Claude Code says working, but it only waits for its next cron wake-up.
    let mut scheduled = session("mini-1", 11, "morning triage", app, SessionState::Working);
    scheduled.info.status = Some(SessionStatus::Idle);
    scheduled.info.activity = Some(Activity {
        kind: ActivityKind::Scheduled,
        label: "next wake-up daily 08:17".into(),
        wake: Some("17 8 * * *".into()),
        since: Some(T - 20 * MIN),
        ..Activity::default()
    });
    scheduled.info.detail = Some("Triaged 4 new issues".into());

    // Waiting on subagents it started: still working.
    let mut background = session("mini-2", 12, "fan out review", app, SessionState::Working);
    background.info.status = Some(SessionStatus::Idle);
    background.info.activity = Some(Activity {
        kind: ActivityKind::Background,
        label: "waiting on 2 subagents".into(),
        ..Activity::default()
    });
    // It told its owner something meanwhile, which they have not seen; `done` did too, and they have.
    background.info.news = Some(SessionNews {
        text: "The first half is reviewed · Two findings so far".into(),
        at: (T - 2 * MIN) * 1000,
        seen: false,
    });
    done.info.news = Some(SessionNews {
        text: "Dark mode is on your phone".into(),
        at: (T - 6 * MIN) * 1000,
        seen: true,
    });

    // Claude Code says working, but nothing runs and its transcript has gone quiet.
    let mut idle = session("mini-1", 13, "stalled refactor", app, SessionState::Working);
    idle.info.status = Some(SessionStatus::Idle);
    idle.info.activity = Some(Activity {
        kind: ActivityKind::Idle,
        label: "idle".into(),
        since: Some(T - 45 * MIN),
        ..Activity::default()
    });

    let mut automated = session("mini-1", 14, "feedback item", app, SessionState::Done);
    automated.info.finished_at = Some(T - MIN);
    automated.info.detail = Some("asked in the thread".into());
    automated.info.automated = Some(pooltime::fleet::proto::Automated {
        waiting_on: Some("chat".into()),
        ..Default::default()
    });
    // They need their owner to do something: one works on, the other's script waited and has ended.
    let mut flagged = session("mini-1", 15, "device tests", app, SessionState::Working);
    flagged.info.status = Some(SessionStatus::Busy);
    flagged.info.needs_you = Some(NeedsYou {
        what: "Plug in your iPhone".into(),
        source: FlagSource::Agent,
        since: T - 7 * 60 * MIN,
        ..NeedsYou::default()
    });
    let mut script = session("mini-1", 16, "mock review", app, SessionState::Done);
    script.info.finished_at = Some(T - 50 * MIN);
    script.info.needs_you = Some(NeedsYou {
        what: "Send feedback on the cart mock".into(),
        blocked: true,
        source: FlagSource::Shell,
        shell_id: Some("b1".into()),
        since: T - 40 * MIN,
        ended: true,
        ..NeedsYou::default()
    });

    let mut offline = session(
        "mini-2",
        40,
        "watch the release channel",
        "/Users/me/src/tools",
        SessionState::Working,
    );
    offline.offline_since = Some(T - 30 * MIN);
    Snapshot {
        machines: vec![mini1, mini2],
        sessions: vec![
            working, blocked, done, failed, stopped, pinned, ordered, remote, degraded, future,
            scheduled, background, idle, automated, flagged, script,
        ],
        // As an older server sends it: the fixture predates server capabilities.
        server_capabilities: vec![],
        // A session of a machine that went offline: listed, not live, until it is back.
        offline_sessions: vec![offline],
        // Left out while false, as servers send it.
        owner_active: false,
        // Left out while empty.
        ssh_sessions: vec![],
        // As an older server sends it.
        start_on: None,
        update_problem: UpdateProblem::of(
            &RolloutStatus {
                target: "1.71.0".into(),
                stopped: Some("mini-1".into()),
                why: Some("1.71.0 did not work here: it exited; still on 1.70.0".into()),
                ..RolloutStatus::default()
            },
            &[],
            vec!["mini-2".into()],
        ),
    }
}

fn join_code() -> JoinCode {
    JoinCode::pinned(
        "https://fleet.example.lan:3470",
        &hex::encode(Sha256::digest(b"pooltime-mobile-fixture")),
        "0123456789abcdef0123456789abcdef",
    )
}

/// `tests/support/fixtures/dashboard.json`: the dashboard's whole state document.
fn dashboard() -> Value {
    let path =
        PathBuf::from(env!("CARGO_MANIFEST_DIR")).join("tests/support/fixtures/dashboard.json");
    serde_json::from_slice(&std::fs::read(path).unwrap()).unwrap()
}

#[test]
fn snapshot_fixture() {
    let snap = snapshot();
    // It parses back to the same value (the unknown field included).
    let text = pretty(&snap);
    assert_eq!(serde_json::from_str::<Snapshot>(&text).unwrap(), snap);
    check("snapshot.json", &text);
}

#[test]
fn join_code_fixtures() {
    let code = join_code();
    let encoded = code.encode();
    assert_eq!(JoinCode::decode(&encoded).unwrap().code, code.code);
    check("join_code.txt", &format!("{encoded}\n"));
    check("join_code.json", &pretty(&code));
    // A system-trust code (server behind a reverse proxy with a public certificate).
    let system = JoinCode::system(
        "https://fleet.example.com",
        "0123456789abcdef0123456789abcdef",
    );
    let encoded = system.encode();
    assert_eq!(JoinCode::decode(&encoded).unwrap(), system);
    check("join_code_system.txt", &format!("{encoded}\n"));
}

#[test]
fn join_response_fixture() {
    let v = json!({
        "token": format!("ptf_{}", "0".repeat(56) + "f1c7f1c7"),
        "role": Role::Admin,
        "name": "phone",
    });
    check("join_response.json", &pretty(&v));
}

#[test]
fn command_fixtures() {
    let ok = json!({
        "machine": "mini-1",
        "result": CommandResult {
            ok: true,
            job_id: Some("a1b2c3d4".into()),
            session_id: Some("a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c".into()),
            ..CommandResult::default()
        },
    });
    check("command_outcome.json", &pretty(&ok));
    // A model change asked for mid-turn.
    let model = json!({
        "machine": "mini-1",
        "result": CommandResult {
            ok: true,
            session_id: Some("a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c".into()),
            model_change: Some(model_change::AFTER_TURN.into()),
            ..CommandResult::default()
        },
    });
    check("model_outcome.json", &pretty(&model));
    // A dispatch's answer: where the session went, and why (here over capacity, with a warning).
    let placed = json!({
        "machine": "mini-1",
        "result": CommandResult {
            ok: true,
            job_id: Some("a1b2c3d4".into()),
            session_id: Some("a1b2c3d4-8b4d-4c7a-9e21-5d0b7a9c3f6c".into()),
            ..CommandResult::default()
        },
        "placement": Placement {
            rule: "all_busy".into(),
            summary: "mini-1: all busy: least bad · busy 8/6 · load 9.5/10 · 2.1 GB free".into(),
            warning: Some("mini-1 is over capacity (busy 8/6): every machine is; started on the least bad".into()),
            busy: 8.0,
            load1: Some(9.5),
            mem_free_bytes: Some(2_254_857_830),
            ..placement()
        },
    });
    check("dispatch_outcome.json", &pretty(&placed));
}

#[test]
fn weights_fixture() {
    use pooltime::fleet::server::weights::WeightRow;
    // `GET /fleet/v1/weights`: one configured project with a suggestion, one configured that
    // behaves, one only seen (medium by default).
    let v = json!({
        "weights": [
            WeightRow {
                project: "app".into(),
                weight: 2.0,
                class: "medium".into(),
                configured: true,
                observed: Some(3.1),
                sessions: 9,
                suggested: Some(3.0),
                suggested_class: Some("heavy".into()),
            },
            WeightRow {
                project: "example/tools".into(),
                weight: 1.0,
                class: "light".into(),
                configured: true,
                observed: Some(0.8),
                sessions: 6,
                ..WeightRow::default()
            },
            WeightRow {
                project: "web".into(),
                weight: 2.0,
                class: "medium".into(),
                configured: false,
                observed: None,
                sessions: 0,
                ..WeightRow::default()
            },
        ],
        "can_apply": true,
    });
    check("weights.json", &pretty(&v));
    check(
        "command_error.json",
        &pretty(&json!({"error": "no online machine has that session"})),
    );
}

#[test]
fn pool_fixtures() {
    let mut status = dashboard();
    let burn = status["analytics"]["burn"].clone();
    assert!(burn.is_object(), "{burn}");
    let obj = status.as_object_mut().unwrap();
    for key in ["journal", "analytics", "keys", "profiles", "storage"] {
        assert!(
            obj.shift_remove(key).is_some(),
            "dashboard.json has no {key}"
        );
    }
    check("pool_status.json", &pretty(&status));
    check("pool_burn.json", &pretty(&burn));
}

/// A transcript page and a live push (a subagent's entries), from the anonymised sample session.
#[test]
fn transcript_fixtures() {
    use pooltime::fleet::claude::transcript::{page_after, sample};
    use pooltime::fleet::transcript::TranscriptPush;
    let dir = tempfile::tempdir().unwrap();
    let main = dir
        .path()
        .join("00000000-0000-4000-8000-000000000001.jsonl");
    std::fs::write(&main, sample::jsonl(&sample::session())).unwrap();
    let sub = dir.path().join("agent-a0000000000000001.jsonl");
    std::fs::write(&sub, sample::jsonl(&sample::subagent())).unwrap();
    let page = page_after(&main, 0, None, None).unwrap();
    let push = TranscriptPush {
        entries: page_after(&sub, 0, None, Some("a0000000000000001"))
            .unwrap()
            .entries,
        after: page.after,
        ..TranscriptPush::default()
    };
    check("transcript_page.json", &pretty(&page));
    check("transcript_push.json", &pretty(&push));
}

/// A page with messages queued while Claude worked and a compaction (its boundary and summary).
#[test]
fn transcript_queued_compact_fixture() {
    use pooltime::fleet::claude::transcript::{page_after, sample};
    let dir = tempfile::tempdir().unwrap();
    let main = dir
        .path()
        .join("00000000-0000-4000-8000-000000000002.jsonl");
    std::fs::write(&main, sample::jsonl(&sample::queued_and_compacted())).unwrap();
    let page = page_after(&main, 0, None, None).unwrap();
    check("transcript_queued_compact.json", &pretty(&page));
}

/// `GET /fleet/v1/push` with the Android Firebase identifiers set.
#[test]
fn push_config_fixture() {
    use pooltime::config::{AndroidPushCfg, PushCfg};
    use pooltime::fleet::server::push::PushConfigView;
    let v = PushConfigView {
        enabled: true,
        events: PushCfg::default().events,
        android: Some(AndroidPushCfg {
            app_id: "1:123456789012:android:0123456789abcdef".into(),
            api_key: "example-firebase-api-key".into(),
            project_id: "pooltime-example".into(),
            sender_id: "123456789012".into(),
        }),
        registered: 1,
        devices: 2,
    };
    let text = pretty(&v);
    assert_eq!(serde_json::from_str::<PushConfigView>(&text).unwrap(), v);
    check("push_config.json", &text);
}

/// `GET …/rewind-points` (supported, and on an untested Claude Code), and `POST …/rewind`'s
/// answers: a dry run, a done rewind, and a failure after the stop.
#[test]
fn rewind_fixtures() {
    use pooltime::fleet::rewind::{RewindMode, RewindOutcome, RewindPoint, RewindPoints};
    let sid = "a1b20001-8b4d-4c7a-9e21-5d0b7a9c3f6c";
    let at = |m: u32| format!("2026-12-13T17:{m:02}:16.160Z");
    let pre_compact = "it is from before the conversation was compacted, and Claude Code can only \
                       rewind to messages after the last compaction";
    let points = RewindPoints {
        session_id: sid.into(),
        supported: true,
        unsupported: None,
        cc_version: Some("2.1.346".into()),
        busy: false,
        points: vec![
            // From before a compaction: neither mode.
            RewindPoint {
                uuid: "0b1c0000-0000-4000-8000-000000000001".into(),
                at: Some(at(2)),
                text: "Set up the project".into(),
                conversation: false,
                conversation_unavailable: Some(pre_compact.into()),
                code: false,
                code_unavailable: Some(pre_compact.into()),
                ..RewindPoint::default()
            },
            // The first prompt after it: code only (no row before it to cut at).
            RewindPoint {
                uuid: "0b1c0000-0000-4000-8000-000000000002".into(),
                at: Some(at(9)),
                text: "Fix the login redirect and add a test".into(),
                files: vec!["src/auth.rs".into(), "tests/redirect.rs".into()],
                conversation: false,
                conversation_unavailable: Some(
                    "it is the session's first message: start a new session with it instead \
                     (its code can be restored)"
                        .into(),
                ),
                code: true,
                ..RewindPoint::default()
            },
            // With an image, and a file outside the git checkout.
            RewindPoint {
                uuid: "0b1c0000-0000-4000-8000-000000000003".into(),
                at: Some(at(21)),
                text: "This screenshot shows the bug [Image #1]".into(),
                images: 1,
                files: vec!["src/auth.rs".into(), "../shared/config.toml".into()],
                uncovered: vec!["../shared/config.toml".into()],
                conversation: true,
                code: true,
                ..RewindPoint::default()
            },
            // Long, cut at the preview's length; no snapshot.
            RewindPoint {
                uuid: "0b1c0000-0000-4000-8000-000000000004".into(),
                at: Some(at(28)),
                text: "Now ".to_owned() + &"refactor the session store ".repeat(11),
                truncated: true,
                conversation: true,
                code: false,
                code_unavailable: Some("Claude Code has no file snapshot for this message".into()),
                ..RewindPoint::default()
            },
        ],
    };
    let text = pretty(&points);
    assert_eq!(serde_json::from_str::<RewindPoints>(&text).unwrap(), points);
    check("rewind_points.json", &text);

    let unsupported = RewindPoints {
        session_id: sid.into(),
        supported: false,
        unsupported: Some(
            "rewind is tested with Claude Code 2.1.346 up to (not including) 2.2.0; this machine \
             has 2.0.12. Update Claude Code, or set [rewind] any_claude_version = true in \
             agent.toml to try anyway"
                .into(),
        ),
        cc_version: Some("2.0.12".into()),
        busy: true,
        points: Vec::new(),
    };
    check("rewind_points_unsupported.json", &pretty(&unsupported));

    let outcome = |dry_run: bool| RewindOutcome {
        mode: RewindMode::Both,
        message_uuid: "0b1c0000-0000-4000-8000-000000000003".into(),
        // An image sent from the phone: the agent appended its saved path to the prompt.
        prompt: "This screenshot shows the bug [Image #1]\nand the redirect loops \
                 [Image: source: /tmp/pooltime-images/0a1b2c3d-1.png]"
            .into(),
        prompt_truncated: false,
        restore: vec!["src/auth.rs".into(), "../shared/config.toml".into()],
        delete: vec!["tests/redirect.rs".into()],
        uncovered: vec!["../shared/config.toml".into()],
        safety_ref: (!dry_run).then(|| format!("refs/pooltime/rewind/{sid}/20261213T173012.204Z")),
        safety_commit: (!dry_run).then(|| "3f2c9a1b7d4e5f60718293a4b5c6d7e8f9012345".into()),
        restarted: !dry_run,
        dry_run,
    };
    let answer = |o: RewindOutcome| {
        json!({
            "machine": "mini-1",
            "result": CommandResult { ok: true, rewind: Some(o), ..CommandResult::default() },
        })
    };
    check("rewind_dry_run.json", &pretty(&answer(outcome(true))));
    check("rewind_outcome.json", &pretty(&answer(outcome(false))));
    let failed = json!({
        "machine": "mini-1",
        "result": CommandResult::err(
            "The files were restored; the work tree from before is kept in \
             refs/pooltime/rewind/a1b20001-8b4d-4c7a-9e21-5d0b7a9c3f6c/20261213T173012.204Z \
             (3f2c9a1); the session was started again.: the conversation does not end at the cut",
        ),
    });
    check("rewind_error.json", &pretty(&failed));
}

/// `v` through the server's type, so that the example is what that type writes.
fn typed<T: serde::de::DeserializeOwned + Serialize>(v: Value) -> T {
    serde_json::from_value(v).unwrap()
}

fn written<T: serde::de::DeserializeOwned + Serialize>(name: &str, v: Value) {
    check(name, &pretty(&typed::<T>(v)));
}

/// A session and a machine with every field the app reads set, which the other examples, built
/// as a fleet would have them, leave out.
#[test]
fn full_fixtures() {
    let dialog = json!({"tool_use_id": "t1", "at": T, "questions": [{
        "question": "Which store?", "header": "Store", "multi_select": true,
        "options": [{"label": "SQLite", "description": "One file", "preview": "shop.db"}],
    }]});
    written::<Snapshot>(
        "snapshot_full.json",
        json!({
            "machines": [{
                "name": "mini-1", "host": "mini-1.local", "user": "me", "ssh": "me@mini-1.local",
                "claude_cmd": "claude", "cc_version": "2.1.0", "online": true, "repos": [],
                "load": {"cores": 10, "custom": 0.5}, "capabilities": [], "location": "local",
                "resources": {
                    "cleaned": [{"at": T, "path": "/Users/me/src/app/target", "bytes": 1024, "reason": "merged"}],
                    "disk_use": [{"name": "Gradle", "bytes": 1024, "trimmed": true}],
                },
            }],
            "sessions": [{
                "machine": "mini-1", "session_id": "s1", "job_id": "j1", "name": "every field",
                "other_ids": ["s0"], "cwd": "/Users/me/src/app", "project_dir": "/Users/me/src/app",
                "project": "example/app", "kind": "background", "state": "blocked",
                "dialog_hook": "t1", "dialog": "t1", "dialogs": true,
                "asked": {"text": "Which store?", "more": 1}, "question": dialog,
                "prompt_hooks": ["p1"], "guessed": true, "dialog_ended": true,
                "plan": {"id": "t2", "text": "1. Add the store", "cut": true},
                "needs_you": {"what": "Plug in your iPhone", "source": "agent", "since": T},
                "with": {"name": "shop", "session": "s2", "pending": true},
                "ports": [{"port": 3000, "process": "node"}],
                "moving": {"move_id": "m1", "to": "mini-2", "from": "mini-1", "step": "cloning",
                    "detail": "cloning 40%", "error": "schedule not restored", "started_at": "2026-12-01T10:00:00Z"},
                "moved_from": "mini-2",
                "automated": {"waiting_on": "chat", "kept": "it has work that isn't pushed"},
                "model_info": {"pending": {"since": T, "error": "the machine is offline"}},
                "board": {"title": "shop", "waiting": 2, "version": "3", "path": "/Users/me/board.json", "live": true},
                "alerts_with": {"list": "l1", "session": "s2", "waits": true, "since": T},
            }],
            "server_capabilities": ["lists"], "owner_active": true, "start_on": "remote",
        }),
    );
    written::<pooltime::fleet::transcript::TranscriptPage>(
        "transcript_page_full.json",
        json!({
            "before": 10, "after": 20, "more": true, "reset": true, "agent_id": "a1",
            "entries": [{
                "offset": 10, "uuid": "u1", "role": "user", "agent_id": "a1", "meta": true,
                "origin": "task-notification", "prompt_source": "typed",
                "blocks": [{"type": "tool_result", "tool_use_id": "t1", "text": "ok", "truncated": true,
                    "is_error": true, "images": 1, "agent_id": "a2"}],
            }],
        }),
    );
    check(
        "peek_outcome.json",
        &pretty(
            &json!({"machine": "mini-1", "result": typed::<CommandResult>(json!({
                "ok": true,
                "peek": {
                "last": {"id": "u1", "text": "Shall I merge it?", "shown": [{"label": "Today", "target": "/Users/me/src/app/now.png", "from": "message"}]},
                "last_text": "Shall I merge it?", "question": dialog, "last_user_at": T, "answered_at": T, "asked_at": T,
                "belongs": [{"said": "Two stores would do.", "shown": [{"label": "New", "target": "https://example.com/new", "from": "dialog"}]}],
                "plan": {"id": "t2", "text": "1. Add the store", "cut": true},
                "wrote": {"asks": "Shall I merge it?", "line": "Shall I merge it?", "choices": ["Merge", "Wait"], "rest": "It is green."},
            },
            }))}),
        ),
    );
    let prompt: pooltime::fleet::proto::PermissionPrompt = typed(json!({
        "id": "p1", "digest": "d1", "tool": "Bash", "cwd": "/Users/me/src/app", "agent": "general-purpose",
        "asked_at": T, "allowable": false, "gap": "cut", "hints": ["blank_run"], "odd_in": ["cwd"],
        "asked_before": {"times": 1, "allowed_at": T},
        "input": [{"name": "command", "type": "string", "text": "rm -rf build", "length": 12, "lines": 1,
            "odd": [{"at": 0, "char": "r"}], "odd_more": true, "odd_name": true, "deletes": [1]}],
    }));
    check("prompt_list.json", &pretty(&json!({"prompts": [prompt]})));
    check("prompt_taken.json", &pretty(&json!({"ok": true})));
    written::<pooltime::fleet::proto::UploadStatus>(
        "upload_status.json",
        json!({"upload_id": "u1", "name": "clip.mp4", "size": 5, "sha256": "0".repeat(64), "mime": "video/mp4",
            "chunk_size": 4194304, "chunks": 1, "received": [0], "state": "failed",
            "path": ".pooltime-uploads/clip.mp4", "error": "the disk is full"}),
    );
    written::<pooltime::fleet::proto::TunnelGrant>(
        "tunnel_grant.json",
        json!({"id": "t1", "expires_in": 30}),
    );
    written::<pooltime::fleet::server::moves::MoveRecord>(
        "move_record.json",
        json!({"id": "m1", "session_id": "s1", "from": "mini-1", "to": "mini-2", "state": "aborted",
            "detail": "given up", "error": "the target is offline",
            "created_at": "2026-12-01T10:00:00Z", "updated_at": "2026-12-01T10:01:00Z"}),
    );
    // Answers the routes build by hand.
    check(
        "move_started.json",
        &pretty(&json!({"move_id": "m1", "to": "mini-2"})),
    );
    check(
        "file_list.json",
        &pretty(&json!({"files": ["src/main.rs"]})),
    );
    check("list_changed.json", &pretty(&json!({"rev": 8})));
    check(
        "list_turned.json",
        &pretty(&json!({"rev": 9, "waits": "mini-1 is offline: it is done when it is back"})),
    );
    check(
        "models.json",
        &pretty(&json!({"data": [{"id": "claude-a", "display_name": "Claude A"}]})),
    );
    check(
        "error_coded.json",
        &pretty(&json!({"error": "the session no longer asks that", "code": "reply_refused"})),
    );
    let app = pooltime::fleet::server::app::AppAnswer {
        app: Some(pooltime::fleet::server::app::AppRelease {
            version: "1.71.0".into(),
            code: 1_071_000,
            size: 20 << 20,
            signer: "0".repeat(64),
        }),
        preparing: false,
    };
    check("app_offer.json", &pretty(&app));
    check(
        "join_code_system.json",
        &pretty(&JoinCode::system(
            "https://fleet.example.com",
            "0123456789abcdef0123456789abcdef",
        )),
    );
    let prefs = typed::<pooltime::fleet::server::push::PushPrefs>(json!({}));
    check(
        "push_registered.json",
        &pretty(&json!({"enabled": true, "prefs": prefs})),
    );
    let mut rewound: Value =
        serde_json::from_str(&std::fs::read_to_string(dir().join("rewind_outcome.json")).unwrap())
            .unwrap();
    rewound["result"]["rewind"]["prompt_truncated"] = json!(true);
    check("rewind_outcome_cut.json", &pretty(&rewound));
}
