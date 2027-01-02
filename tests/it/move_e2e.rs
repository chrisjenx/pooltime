//! Moves end to end: two real agents (`laptop` and `mini-1`) on one machine, each with real
//! Claude Code in a temporary profile answered by the fake upstream, real git, and the real
//! fleet server driving the move as `pooltime fleet move` asks for it ([`rig`]). Unlike
//! `fleet_move` (a shell-script `claude`), what Claude Code does on a resume, a stop, a remove
//! and a wind-down is its own.
//!
//! Runs only with `POOLTIME_MOVE_E2E=1` (the Claude Code compat CI job, and before a release):
//! it needs `claude` on `PATH` and starts Claude Code's background service for each temporary
//! profile (stopped at the end). The files go as a pack through the server: rsync over fleet
//! SSH needs a real sshd, so the agents run without `[shell]`. At most [`AT_A_TIME`] tests run at
//! once: each has a folder, server, agents, model and Claude Code services of its own, and is
//! mostly waiting.
//!
//! The matrix (the session-move v2 spec, PR 2), one test each: a linked worktree, the main
//! checkout, a detached HEAD, a branch with no upstream, a dirty main checkout on the target, a
//! target main checkout ahead, a repo the target lacks, a round trip home, a handover asking
//! to wait for instructions, and one given while a shell and a subagent still run. Both agents are this build, so every one moves the whole work
//! tree (`move_tree`); `e2e_whole_tree` looks at what that carries, leaves and cleans up. The
//! commits go with git (`move_git_ssh`). Neither agent takes shells, so they come in the pack's
//! bundle (`e2e_commits_in_the_pack_when_no_git_way_works`, the remote unreachable too), or,
//! when that bundle can't apply on the mini, through the rig's bare remote on a temporary
//! branch the mini asks for (`e2e_commits_through_the_remote`). And a session cleared since it
//! started, there and back (`e2e_a_cleared_session_moves_and_comes_home`). Two things of Claude Code's own
//! that a move must get over: a process that crashes as the session is resumed, and a model that never
//! says what to call a session.
//!
//! The same rig tries replies to a session ([`replies`]), and sessions that go on after a power cut
//! ([`resume`]), an assistant that is started for its news ([`news`]), one that is set up ([`setup`])
//! one for a list that was taken over ([`take_over`]) and one from the pool alone ([`alone`]). And a session that forgot its flag ([`flags`]).

mod alone;
mod flags;
mod news;
mod replies;
mod resume;
mod rig;
mod setup;
mod take_over;

use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicUsize, Ordering};
use std::sync::Arc;
use std::time::Duration;

use serde_json::{json, Value};

use crate::support::fake_anthropic::{Recorded, Reply};
use rig::{git, read, write, Rig, Session, Setup};

/// How many of these tests run at once, on any machine (each runs two Claude Code services).
const AT_A_TIME: usize = 4;

/// Whether these tests run (`POOLTIME_MOVE_E2E` set), and this one's turn among them.
async fn gate() -> Option<tokio::sync::SemaphorePermit<'static>> {
    static TURNS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(AT_A_TIME);
    std::env::var_os("POOLTIME_MOVE_E2E")?;
    Some(TURNS.acquire().await.unwrap())
}

/// A worktree `.claude/worktrees/<name>` of the laptop's repo on a new branch `name`.
fn worktree(rig: &Rig, name: &str) -> PathBuf {
    let repo = rig.laptop.repo();
    let rel = format!(".claude/worktrees/{name}");
    git(repo, &["worktree", "add", "-q", "-b", name, &rel]);
    repo.join(rel)
}

/// A commit in `dir` adding `file`; its id.
fn commit(dir: &Path, file: &str) -> String {
    write(&dir.join(file), &format!("{file}\n"));
    git(dir, &["add", file]);
    git(dir, &["commit", "-qm", file]);
    git(dir, &["rev-parse", "HEAD"])
}

/// The moved session's refs kept on `repo`'s machine (the undo).
fn moved_refs(repo: &Path, sid: &str) -> String {
    git(
        repo,
        &[
            "for-each-ref",
            "--format=%(refname)",
            &format!("refs/pooltime/moved/{sid}/"),
        ],
    )
}

/// Move `s` to `to` and follow it to done, then wait for the resumed session's first message
/// to reach the model from `to`'s profile: the resume's own note, with the handover the session
/// gave when it was wound down. The move's id.
async fn move_done(rig: &Rig, s: &Session, to: &str) -> String {
    let from = if to == "laptop" { "mini-1" } else { "laptop" };
    let since = rig.asked_so_far();
    let id = rig.start_move(&s.sid, to).await;
    rig.follow(&id, "done").await;
    let handover = rig.handover();
    rig.wait(
        "the resumed session to ask the model with the resume's note and the handover",
        rig::SESSION_WAIT,
        async |r| r.resumed_with(since, from, to, &handover).then_some(()),
    )
    .await;
    id
}

/// After a move to the mini: the laptop's worktree `wt` went and its work is kept in a ref.
fn laptop_worktree_gone(rig: &Rig, s: &Session, wt: &Path) {
    assert!(!wt.exists(), "the laptop's worktree is still there");
    assert!(
        !moved_refs(rig.laptop.repo(), &s.sid).is_empty(),
        "the moved work is not kept on the laptop"
    );
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_linked_worktree() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);
    let main_before = git(rig.laptop.repo(), &["status", "--porcelain"]);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo().join(".claude/worktrees/feat"));
    rig.has_wip(&there);
    assert_eq!(git(&there, &["branch", "--show-current"]), "feat");
    assert!(
        read(&there.join(".claude/scheduled_tasks.json")).contains("\"c1\""),
        "the schedule did not move"
    );
    laptop_worktree_gone(&rig, &s, &wt);
    assert_eq!(
        git(rig.laptop.repo(), &["status", "--porcelain"]),
        main_before
    );
    rig.records_closed(&id).await;
}

/// Claude Code starts a session whose process ended anew, but without the message it was started with
/// (#860): a moved session gets that again, and once.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_moved_session_whose_process_crashes_still_gets_its_message() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);
    let since = rig.asked_so_far();
    let id = rig.start_move(&s.sid, "mini-1").await;
    tokio::task::block_in_place(|| rig.mini.crash_next(&s.sid));
    rig.follow(&id, "done").await;
    let handover = rig.handover();
    rig.wait("the message", rig::SESSION_WAIT, async |r| {
        r.resumed_with(since, "laptop", "mini-1", &handover)
            .then_some(())
    })
    .await;
    // Once, also a while later.
    tokio::time::sleep(Duration::from_secs(5)).await;
    let said = rig::told(&read(&rig.mini.transcript(&s.sid).unwrap()));
    let first = "[pooltime] This session moved from laptop to mini-1.";
    let times = said.iter().filter(|r| r["type"] == "user");
    let times = times.filter(|r| r["message"].to_string().contains(first));
    assert_eq!(times.count(), 1);
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_main_checkout() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let repo = rig.laptop.repo().to_path_buf();
    let s = rig.start_session(&repo).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    // The mini's main checkout is clean and at the session's commit: the session goes there.
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo());
    rig.has_wip(&there);
    assert_eq!(git(&there, &["branch", "--show-current"]), "main");
    // The laptop's main checkout stays as it is (it is not the session's to remove), the
    // moved work also kept in a ref.
    rig.has_wip_unmoved(&repo);
    assert!(!moved_refs(&repo, &s.sid).is_empty());
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_detached_head() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    let head = commit(&wt, "local.txt");
    git(&wt, &["checkout", "-q", "--detach"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert!(
        there.starts_with(rig.mini.repo().join(".claude/worktrees")),
        "{}",
        there.display()
    );
    rig.has_wip(&there);
    // The commit only the laptop had came along, checked out as it was: detached.
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(&there, &["branch", "--show-current"]),
        "",
        "the detached HEAD came back on a branch"
    );
    assert_eq!(read(&there.join("local.txt")), "local.txt\n");
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_no_upstream() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    // A branch never pushed, with a commit of its own.
    let wt = worktree(&rig, "feat");
    let head = commit(&wt, "local.txt");
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo().join(".claude/worktrees/feat"));
    rig.has_wip(&there);
    assert_eq!(git(&there, &["branch", "--show-current"]), "feat");
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), head);
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_commits_through_the_remote() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    // Without `[shell]`, and the pack's bundle can't apply on the mini: the laptop's view of
    // the remote's `main` is stale, at an unpushed commit neither the mini nor the remote has,
    // and the bundle is cut there. So the mini asks the laptop (through the server) for the
    // remote: the unpushed commits go on a temporary branch the mini deletes once it has them;
    // the work in progress never goes there.
    let origin = PathBuf::from(git(rig.laptop.repo(), &["remote", "get-url", "origin"]));
    let wt = worktree(&rig, "feat");
    let first = commit(&wt, "first.txt");
    let head = commit(&wt, "local.txt");
    let repo = rig.laptop.repo();
    git(repo, &["update-ref", "refs/remotes/origin/main", &first]);
    git(
        repo,
        &[
            "symbolic-ref",
            "refs/remotes/origin/HEAD",
            "refs/remotes/origin/main",
        ],
    );
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.has_wip(&there);
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(
            &origin,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        ),
        "refs/heads/main",
        "a temporary branch, or the session's own, is left on the remote"
    );
    // That is the way they came: the mini says so.
    let said = read(&rig.mini.log);
    assert!(
        said.contains(
            "the session's commits: fetched from the git remote's temporary branch, pushed when \
             asked"
        ),
        "the commits did not come through the remote:\n{}",
        tail_of(&said)
    );
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_commits_in_the_pack_when_no_git_way_works() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    // The laptop's remote can't be reached, and no ssh: the check says the commits go in the
    // pack, and the mini takes them from its bundle.
    let origin = PathBuf::from(git(rig.laptop.repo(), &["remote", "get-url", "origin"]));
    let wt = worktree(&rig, "feat");
    let head = commit(&wt, "local.txt");
    let gone = rig.laptop.repo().with_file_name("gone.git");
    git(
        rig.laptop.repo(),
        &["remote", "set-url", "origin", gone.to_str().unwrap()],
    );
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.has_wip(&there);
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), head);
    assert_eq!(
        git(
            &origin,
            &["for-each-ref", "--format=%(refname)", "refs/heads/"]
        ),
        "refs/heads/main"
    );
    let said = read(&rig.mini.log);
    assert!(
        said.contains("the session's commits: in the pack's bundle"),
        "the commits did not come in the pack:\n{}",
        tail_of(&said)
    );
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

/// The last lines of a log, for a failure.
fn tail_of(log: &str) -> String {
    let lines: Vec<&str> = log.lines().collect();
    lines[lines.len().saturating_sub(60)..].join("\n")
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_dirty_target_main() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let mini_repo = rig.mini.repo().to_path_buf();
    write(&mini_repo.join("README.md"), "the mini's own edit\n");
    let repo = rig.laptop.repo().to_path_buf();
    let s = rig.start_session(&repo).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    // Not into the mini's main checkout, which has changes of its own: a worktree beside it.
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert!(
        there.starts_with(mini_repo.join(".claude/worktrees")),
        "{}",
        there.display()
    );
    rig.has_wip(&there);
    assert_eq!(
        read(&mini_repo.join("README.md")),
        "the mini's own edit\n",
        "the mini's main checkout was touched"
    );
    assert_eq!(git(&mini_repo, &["branch", "--show-current"]), "main");
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_target_main_ahead() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let mini_repo = rig.mini.repo().to_path_buf();
    let mini_head = commit(&mini_repo, "mini.txt");
    let repo = rig.laptop.repo().to_path_buf();
    let laptop_head = git(&repo, &["rev-parse", "HEAD"]);
    let s = rig.start_session(&repo).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    // The mini's main is ahead: never merged into; the session gets `.claude/worktrees/main`
    // on a branch of its own at its own commit, its upstream kept.
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, mini_repo.join(".claude/worktrees/main"));
    rig.has_wip(&there);
    let branch = git(&there, &["branch", "--show-current"]);
    assert!(branch.starts_with("main-moved-"), "{branch}");
    assert_eq!(git(&there, &["rev-parse", "HEAD"]), laptop_head);
    assert_eq!(
        git(&there, &["rev-parse", "--abbrev-ref", "@{upstream}"]),
        "origin/main"
    );
    assert_eq!(git(&mini_repo, &["rev-parse", "HEAD"]), mini_head);
    assert_eq!(git(&mini_repo, &["status", "--porcelain"]), "");
    rig.records_closed(&id).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_repo_missing_on_the_target() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup {
        mini_has_repo: false,
        ..Setup::default()
    })
    .await;
    let wt = worktree(&rig, "feat");
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);
    let transcript = rig
        .laptop
        .transcript(&s.sid)
        .expect("the session's transcript");
    let before = rig::told(&read(&transcript));
    assert_eq!(before.len(), 1, "{before:?}");

    // Refused before the session is told anything: the origin is no project the mini could
    // clone. The server refuses it from the mini's report (409); were the mini's report behind,
    // the mini's own check would (the move fails at its check).
    let (code, out) = rig.ask_move(&s.sid, "mini-1").await;
    let error = match code {
        409 => out["error"].as_str().unwrap_or_default().to_owned(),
        202 => {
            let rec = rig.follow(out["move_id"].as_str().unwrap(), "failed").await;
            rec["error"].as_str().unwrap_or_default().to_owned()
        }
        _ => panic!("{code} {out}"),
    };
    assert!(
        error.contains("mini-1 has no copy of") && error.contains("can't be cloned"),
        "{code} {out} {error}"
    );
    // The session was never told, stopped or moved: it runs on the laptop with its work.
    let row = rig.laptop.row(&s.sid).await.unwrap();
    let row = row.expect("the session on the laptop");
    assert!(row["pid"].is_number(), "the session was stopped: {row}");
    assert!(rig.mini.row(&s.sid).await.unwrap().is_none());
    assert_eq!(
        rig::told(&read(&transcript)),
        before,
        "the session was told something"
    );
    rig.has_wip_unmoved(&wt);
    assert!(moved_refs(rig.laptop.repo(), &s.sid).is_empty());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_round_trip_home() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.records_closed(&id).await;

    // And back, unchanged: the same folder and branch it left.
    let back = move_done(&rig, &s, "laptop").await;
    let home = rig.runs_on(&s.sid, &rig.laptop, &rig.mini).await;
    assert_eq!(home, wt, "the session did not come back to its folder");
    rig.has_wip(&home);
    assert_eq!(git(&home, &["branch", "--show-current"]), "feat");
    assert!(!there.exists(), "the mini's worktree is still there");
    rig.records_closed(&back).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_handover_waits_for_instructions() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    // A handover that reads as waiting on the user: Claude Code may label the idle session
    // blocked, which must still count as wound down.
    let handover = "Nothing was running. I'll wait for instructions on the new machine.";
    rig.set_handover(handover);
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo().join(".claude/worktrees/feat"));
    rig.has_wip(&there);
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

/// The scripted model: told to wind down, the session starts a shell and a subagent in the background
/// and gives its handover while both still run.
fn hands_over_early(r: &Recorded, handover: &str) -> Reply {
    let body = r.json();
    let stream = body["stream"].as_bool().unwrap_or(false);
    let (said, all) = (replies::user_text(&body), body["messages"].to_string());
    if said.contains("SUBTASK-IT") {
        return rig::answer("SUBTASK-ENDED", stream).delay_headers(Duration::from_secs(16));
    }
    if !said.contains(rig::WIND_DOWN_START) {
        return rig::answer("ok", stream);
    }
    if replies::has_tool(&body, "Bash") && !all.contains("toolu_shell") {
        let input = json!({"command": "sleep 12; echo ended > shell.txt", "description": "Wait",
            "run_in_background": true});
        return rig::tool_call("toolu_shell", "Bash", &input, stream);
    }
    if replies::has_tool(&body, "Agent") && !all.contains("toolu_agent") {
        let input = json!({"description": "Wait", "prompt": "SUBTASK-IT",
            "subagent_type": "general-purpose", "run_in_background": true});
        return rig::tool_call("toolu_agent", "Agent", &input, stream);
    }
    rig::answer(handover, stream)
}

/// A session that gave its handover is stopped at once only when nothing of it runs (#757): a shell
/// and a subagent in the background end first, and what came of them moves along.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_what_runs_in_the_background_ends_before_the_move() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let handover = rig.handover();
    rig.fake.route("/v1/messages", move |r: &Recorded, _| {
        hands_over_early(r, &handover)
    });
    let file = rig.laptop.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["permissions"] = json!({"defaultMode": "default", "allow": ["Bash", "Agent"]});
    write(&file, &v.to_string());
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);

    // What the move goes by to stop a session soon after its answer. Without it every move waits
    // 90 s more, and nothing else here would tell.
    rig.wait(
        "the idle session to be at rest",
        rig::SESSION_WAIT,
        async |r| {
            let job = pooltime::fleet::claude::state::read(&r.laptop.config, &s.sid[..8])?;
            let said = read(&r.laptop.transcript(&s.sid)?);
            let mut rows = said
                .lines()
                .filter_map(|l| serde_json::from_str::<Value>(l).ok());
            let last = rows.rfind(|r| r["type"] == "assistant")?;
            // Nor does anything Claude Code writes after a turn look like more to come.
            let over = pooltime::fleet::claude::last::end_of(&said, |_| true)?.over;
            (job.at_rest() && last["message"]["stop_reason"] == "end_turn" && !over).then_some(())
        },
    )
    .await;

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.has_wip(&there);
    assert_eq!(read(&there.join("shell.txt")), "ended\n");
    let moved = read(&rig.mini.transcript(&s.sid).unwrap());
    assert!(moved.contains("SUBTASK-ENDED"), "the subagent was cut off");
    laptop_worktree_gone(&rig, &s, &wt);
    rig.records_closed(&id).await;
}

/// Claude Code asks the model what to call a session after each turn, and only then writes to the job's
/// file that the turn is over (#871). An answer that doesn't come holds no move up: the session is idle
/// after a minute, and has given its handover.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_move_goes_on_while_claude_code_waits_for_the_sessions_label() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let handover = rig.handover();
    let held_back = Arc::new(AtomicUsize::new(0));
    let held = held_back.clone();
    rig.fake.route("/v1/messages", move |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let said = replies::user_text(&body);
        let of_the_handover = said.contains("Current state:") && said.contains(&handover);
        let reply = rig::answer(&rig::reply_text(&body, &handover), stream);
        match of_the_handover {
            true => {
                held.fetch_add(1, Ordering::Relaxed);
                reply.delay_headers(Duration::from_secs(600))
            }
            false => reply,
        }
    });
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    rig.add_wip(&s);
    let id = move_done(&rig, &s, "mini-1").await;
    // Else this says nothing: Claude Code may word that request in another way by now.
    assert!(
        held_back.load(Ordering::Relaxed) > 0,
        "no label was asked for"
    );
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.has_wip(&there);
    rig.records_closed(&id).await;
}

/// `claude rm` deletes the job's folder with its tmp folder, so an idle session with files there
/// is wound down first, and what it copies into `.scratch/` comes along.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_idle_session_with_job_tmp_files() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    // No schedule and nothing running: only the files in its tmp folder wind it down.
    let s = rig.start_session(&wt).await;
    let row = rig.laptop.row(&s.sid).await.unwrap().expect("the job");
    let job = rig
        .laptop
        .config
        .join("jobs")
        .join(row["id"].as_str().unwrap());
    assert!(job.join("state.json").is_file(), "{}", job.display());
    // Claude Code puts nothing there itself, which would wind down every session.
    let own = std::fs::read_dir(job.join("tmp")).map_or(0, |d| d.count());
    assert_eq!(own, 0, "Claude Code's own files in the job's tmp folder");
    let outside = rig.laptop.fleet.join("outside.txt");
    write(&outside, "not the job's\n");
    write(&job.join("tmp/run/out.txt"), "a result\n");
    write(&job.join("beside.txt"), "beside tmp\n");
    std::os::unix::fs::symlink(&outside, job.join("tmp/link")).unwrap();
    // As the message asks: `.scratch/`, which git ignores by its own `.gitignore`.
    write(&wt.join(".scratch/.gitignore"), "*\n");
    write(&wt.join(".scratch/out.txt"), "a result\n");

    // `move_done` sees the handover in the resume's note: it was wound down.
    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(read(&there.join(".scratch/out.txt")), "a result\n");
    assert_eq!(read(&there.join(".scratch/.gitignore")), "*\n");
    rig.records_closed(&id).await;
    laptop_worktree_gone(&rig, &s, &wt);
    assert!(!job.join("tmp").exists(), "claude rm left the tmp folder");
    assert!(!job.exists(), "claude rm left the job's folder");
    assert_eq!(read(&outside), "not the job's\n");
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_whole_tree() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let wt = worktree(&rig, "feat");
    git(&wt, &["push", "-qu", "origin", "feat"]);
    let s = rig.start_session(&wt).await;
    // Build output (left: `target/` git ignores whole), a note in that build output (left with
    // it) and an ignored secret with an ordinary name (listed, never sent, and it keeps the
    // laptop's worktree).
    rig.add_wip(&s);
    write(&wt.join("target/notes.md"), "a note in build output\n");
    write(
        &wt.join("notes/deploy.local.sh"),
        "#!/bin/sh\nexport GITHUB_TOKEN=ghp_placeholderplaceholder\n",
    );

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo().join(".claude/worktrees/feat"));
    rig.has_wip(&there);
    assert!(!there.join("notes/deploy.local.sh").exists());
    assert!(!there.join("target").exists());
    let src = rig.laptop.record(&id).expect("the laptop's record");
    let skipped = src["skipped"].to_string();
    assert!(skipped.contains("notes/deploy.local.sh"), "{skipped}");
    assert!(!skipped.contains("ghp_"), "{skipped}");
    let tgt = rig.mini.record(&id).expect("the mini's record");
    assert!(!tgt.to_string().contains("ghp_"), "{tgt}");

    // The secret the mini can't get back keeps the laptop's worktree, locked, and the move says
    // so; the job is gone (`runs_on` above: not listed there), and nothing is copied aside.
    rig.records_closed(&id).await;
    let src = rig.laptop.record(&id).expect("the laptop's record");
    assert!(src["kept"].is_null(), "{src}");
    assert!(
        src["detail"]
            .as_str()
            .is_some_and(|d| d.contains("it holds files the move did not carry")),
        "{src}"
    );
    let locked = |wt: &Path| {
        PathBuf::from(git(
            wt,
            &[
                "rev-parse",
                "--path-format=absolute",
                "--git-path",
                "locked",
            ],
        ))
        .is_file()
    };
    assert!(locked(&wt), "the kept worktree is not locked");
    assert_eq!(git(&wt, &["branch", "--show-current"]), "feat");
    assert_eq!(
        read(&wt.join("notes/deploy.local.sh")),
        "#!/bin/sh\nexport GITHUB_TOKEN=ghp_placeholderplaceholder\n"
    );
    assert_eq!(
        read(&wt.join("target/notes.md")),
        "a note in build output\n"
    );
    assert!(!rig.laptop.fleet.join(format!("moves/{id}.left")).exists());

    // Moved back: into that same folder, the files that stayed in it, no longer locked.
    let back = move_done(&rig, &s, "laptop").await;
    let home = rig.runs_on(&s.sid, &rig.laptop, &rig.mini).await;
    assert_eq!(home, wt, "the session did not come back to its folder");
    rig.has_wip_unmoved(&home);
    assert!(wt.join("notes/deploy.local.sh").is_file());
    assert!(!locked(&wt), "the session's worktree is still locked");
    rig.records_closed(&back).await;
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_whole_tree_round_trip_keeps_an_untracked_secret_home() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let repo = rig.laptop.repo().to_path_buf();
    let s = rig.start_session(&repo).await;
    rig.add_wip(&s);
    // Untracked and not ignored, named like a secret: never sent, never in a commit.
    let secret = "key: VALUE-S-FAKE-123456\n";
    write(&repo.join("config/secrets.yml"), secret);

    let id = move_done(&rig, &s, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    assert_eq!(there, rig.mini.repo());
    assert!(!there.join("config/secrets.yml").exists());
    assert_eq!(read(&repo.join("config/secrets.yml")), secret);
    rig.records_closed(&id).await;

    // And home again: the laptop's main checkout takes the session back, the secret as it was.
    let back = move_done(&rig, &s, "laptop").await;
    let home = rig.runs_on(&s.sid, &rig.laptop, &rig.mini).await;
    assert_eq!(home, repo, "the session did not come back to its folder");
    assert_eq!(read(&home.join("README.md")), "hello, moved\n");
    assert_eq!(read(&home.join("config/secrets.yml")), secret);
    rig.records_closed(&back).await;
    for r in [&repo, &rig.mini.repo().to_path_buf()] {
        let all = git(r, &["log", "--all", "--name-only", "--format="]);
        assert!(!all.contains("secrets.yml"), "{all}");
    }
}

/// `/clear` the session on `m`, then send it `prompt`: the id of the conversation it runs then.
async fn clear(rig: &Rig, m: &rig::Machine, s: &Session, prompt: &str) -> String {
    let before = m.job(&s.sid)["resumeSessionId"].clone();
    for text in ["/clear", prompt] {
        if let Err(e) = m.cli.reply_session(&s.sid, text).await {
            rig.fail(&format!("sending {text}: {e:#}")).await;
        }
        rig.wait(
            "the session to run a new conversation",
            rig::SESSION_WAIT,
            async |_| {
                let now = m.job(&s.sid)["resumeSessionId"].clone();
                let t = m.transcript(now.as_str()?)?;
                (now != before
                    && now != s.sid.as_str()
                    && (text == "/clear" || read(&t).contains(prompt)))
                .then_some(())
            },
        )
        .await;
    }
    rig.wait("the session to answer", rig::SESSION_WAIT, async |_| {
        (m.row(&s.sid).await.ok()??["status"] == "idle").then_some(())
    })
    .await;
    m.job(&s.sid)["resumeSessionId"]
        .as_str()
        .unwrap()
        .to_owned()
}

/// A session cleared since it started runs another conversation than its first (#342): that one
/// moves, asked for by the id the session knows itself by; again after another clear, home.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_cleared_session_moves_and_comes_home() {
    let Some(_turn) = gate().await else { return };
    let rig = Rig::new(Setup::default()).await;
    let repo = rig.laptop.repo().to_path_buf();
    let s = rig.start_session(&repo).await;
    rig.add_wip(&s);
    let first = rig.laptop.transcript(&s.sid).unwrap();
    let now = clear(&rig, &rig.laptop, &s, "the kiwi conversation").await;
    let had = read(&first);

    // By its current id, as `/pooltime:move` asks ($CLAUDE_CODE_SESSION_ID).
    let asked = Session {
        sid: now.clone(),
        folder: s.folder.clone(),
    };
    rig.wait(
        "the fleet to know its other id",
        rig::SESSION_WAIT,
        async |r| {
            let snap = r.view.snapshot().await?;
            snap.sessions.iter().any(|x| x.info.is(&now)).then_some(())
        },
    )
    .await;
    let id = move_done(&rig, &asked, "mini-1").await;
    let there = rig.runs_on(&s.sid, &rig.mini, &rig.laptop).await;
    rig.has_wip(&there);
    rig.records_closed(&id).await;
    // The same session and job, and the model saw the conversation it was in, not the first.
    assert_eq!(rig.mini.job(&s.sid)["sessionId"], s.sid.as_str());
    let t = read(&rig.mini.transcript(&s.sid).unwrap());
    assert!(t.contains("the kiwi conversation") && !t.contains("say ok"));
    assert!(rig.asked_with(
        "mini-1",
        &["This session moved from laptop", "the kiwi conversation"]
    ));
    assert_eq!(
        read(&first),
        had,
        "its first conversation stays on the laptop"
    );
    // The mini's agent finds it by the id it had on the laptop.
    let known = pooltime::fleet::claude::peek::canonical_session(&rig.mini.config, &now);
    assert_eq!(known.as_deref(), Some(s.sid.as_str()));

    clear(&rig, &rig.mini, &s, "the mango conversation").await;
    let id = move_done(&rig, &s, "laptop").await;
    let back = rig.runs_on(&s.sid, &rig.laptop, &rig.mini).await;
    assert_eq!(back, repo, "not back in the checkout it left");
    rig.records_closed(&id).await;
    let home = rig.laptop.transcript(&s.sid).unwrap();
    assert!(read(&home).contains("the mango conversation"));
    assert!(rig.asked_with(
        "laptop",
        &["This session moved from mini-1", "the mango conversation"]
    ));
    // Its first conversation had that file name here: kept under another.
    let kept = std::fs::read_dir(home.parent().unwrap()).unwrap().flatten();
    let kept = kept.filter(|e| e.path().is_file() && e.path() != home);
    assert!(kept.into_iter().any(|e| read(&e.path()) == had));
}
