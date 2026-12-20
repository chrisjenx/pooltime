//! A session moved between two real agents (`laptop`, a local machine, and `mini-1`, a remote
//! one) through the real fleet server over TLS on loopback. Each machine has its own fake
//! `claude` and a clone of one bare origin; the session works in a worktree Claude Code made on
//! the laptop.

use std::collections::BTreeMap;
use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use pooltime::fleet::agent::AgentConfig;
use pooltime::fleet::proto::MachineLocation;
use pooltime::fleet::server::moves::MoveTiming;
use pooltime::fleet::server::uploads::UploadSettings;
use pooltime::fleet::server::Settings;
use serde_json::{json, Value};

use crate::fleet_agent::{join_and_configure, spawn_agent, Agent, Fake, Server, View};
use crate::support::{procs, until};

/// Claude Code's version on both machines: within the range moving is tested on.
const CC_VERSION: &str = "2.1.353 (Claude Code)";

/// How often the agents report here: far below [`OFFLINE_STALE_AFTER`] (the agent's default,
/// 2 s, is too close to it).
const REPORT_EVERY: Duration = Duration::from_millis(300);

/// When the server counts an agent offline in the offline test: ten report intervals.
const OFFLINE_STALE_AFTER: Duration = Duration::from_secs(3);

/// How long a move may take here (the full one waits for the session to wind down, which the
/// source looks at every 5 s).
const MOVE_WAIT: Duration = Duration::from_secs(60);

fn git(dir: &Path, args: &[&str]) -> String {
    let mut c = pooltime::fleet::git::command();
    c.arg("-C")
        .arg(dir)
        .args(["-c", "user.name=t", "-c", "user.email=t@example.com"])
        .args([
            "-c",
            "init.defaultBranch=main",
            "-c",
            "commit.gpgsign=false",
        ])
        .args(args);
    let out = procs::output(&mut c);
    assert!(
        out.status.success(),
        "git {args:?}: {}",
        String::from_utf8_lossy(&out.stderr)
    );
    String::from_utf8_lossy(&out.stdout).trim().to_owned()
}

fn write(p: &Path, body: &str) {
    std::fs::create_dir_all(p.parent().unwrap()).unwrap();
    std::fs::write(p, body).unwrap();
}

fn read(p: &Path) -> String {
    std::fs::read_to_string(p).unwrap_or_else(|e| panic!("{}: {e}", p.display()))
}

/// Every file under `dir` (relative path to bytes), leaving out `.git` and Claude Code's
/// worktrees.
fn files(dir: &Path) -> BTreeMap<PathBuf, Vec<u8>> {
    fn walk(root: &Path, rel: &Path, out: &mut BTreeMap<PathBuf, Vec<u8>>) {
        for e in std::fs::read_dir(root.join(rel)).unwrap().flatten() {
            let r = rel.join(e.file_name());
            if r == Path::new(".git") || r == Path::new(".claude/worktrees") {
                continue;
            }
            let t = e.file_type().unwrap();
            if t.is_dir() {
                walk(root, &r, out);
            } else {
                out.insert(r, std::fs::read(e.path()).unwrap());
            }
        }
    }
    let mut out = BTreeMap::new();
    walk(dir, Path::new(""), &mut out);
    out
}

/// One machine: its fake `claude` (whose `config` folder is its Claude Code profile), fleet
/// folder and agent.
struct Machine {
    fake: Fake,
    fleet: tempfile::TempDir,
    cfg: AgentConfig,
    agent: Option<Agent>,
}

impl Machine {
    fn start(&mut self) {
        assert!(self.agent.is_none());
        self.agent = Some(spawn_agent(self.cfg.clone(), &self.fake));
    }

    async fn stop(&mut self) {
        if let Some(a) = self.agent.take() {
            a.stop().await;
        }
    }

    fn config(&self) -> PathBuf {
        self.fake.dir.path().join("config")
    }

    /// The `claude` calls made here, as `(folder, args)`, without the listings and version
    /// checks.
    fn calls(&self) -> Vec<(PathBuf, String)> {
        self.fake
            .calls()
            .lines()
            .filter_map(|l| l.split_once('|'))
            .filter(|(_, a)| !a.starts_with("agents") && !a.starts_with("--version"))
            .map(|(cwd, a)| (PathBuf::from(cwd), a.to_owned()))
            .collect()
    }

    fn args(&self) -> Vec<String> {
        self.calls().into_iter().map(|(_, a)| a).collect()
    }

    /// The agent's record of move `id`, once it has one.
    fn record(&self, id: &str) -> Option<Value> {
        let bytes = std::fs::read(self.fleet.path().join(format!("moves/{id}.json"))).ok()?;
        serde_json::from_slice(&bytes).ok()
    }
}

struct Rig {
    _tmp: tempfile::TempDir,
    server: Option<Server>,
    view: View,
    sid: String,
    job: String,
    /// The laptop's main checkout.
    repo: PathBuf,
    /// The session's folder on the laptop: a worktree Claude Code made.
    folder: PathBuf,
    mini_repo: PathBuf,
    laptop: Machine,
    mini: Machine,
}

/// A fake `claude` answering as version [`CC_VERSION`].
fn fake() -> Fake {
    let f = Fake::new();
    std::fs::write(f.dir.path().join("version"), format!("{CC_VERSION}\n")).unwrap();
    f
}

impl Rig {
    /// The server (a machine unheard of for `stale_after` is offline; moves ticked and their
    /// commands sent again often) and both agents running, the laptop with session `sid` in its
    /// worktree `feat`: a change to a tracked file, an ignored `docs/plan.md` and a durable
    /// cron. Its job is idle with a process; told to wind down, it answers with a handover.
    async fn new(sid: &str, stale_after: Duration) -> Rig {
        let job = sid[..8].to_owned();
        let tmp = tempfile::tempdir().unwrap();
        let root = tmp.path().canonicalize().unwrap();

        let origin = root.join("origin.git");
        std::fs::create_dir_all(&origin).unwrap();
        git(&origin, &["init", "-q", "--bare"]);
        let repo = root.join("laptop/app");
        std::fs::create_dir_all(&repo).unwrap();
        git(&repo, &["init", "-q"]);
        write(&repo.join("README.md"), "hello\n");
        write(
            &repo.join(".gitignore"),
            ".claude/worktrees/\ndocs/plan.md\n",
        );
        git(&repo, &["add", "-A"]);
        git(&repo, &["commit", "-qm", "one"]);
        git(
            &repo,
            &["remote", "add", "origin", origin.to_str().unwrap()],
        );
        git(&repo, &["push", "-q", "origin", "main"]);
        git(&repo, &["fetch", "-q", "origin"]);
        let mini_repo = root.join("mini/app");
        std::fs::create_dir_all(mini_repo.parent().unwrap()).unwrap();
        git(
            &root,
            &[
                "clone",
                "-q",
                origin.to_str().unwrap(),
                mini_repo.to_str().unwrap(),
            ],
        );

        // The session's worktree, its work in progress and its schedule.
        git(
            &repo,
            &[
                "worktree",
                "add",
                "-q",
                "-b",
                "worktree-feat",
                ".claude/worktrees/feat",
            ],
        );
        let folder = repo.join(".claude/worktrees/feat");
        write(&folder.join("README.md"), "hello, moved\n");
        write(&folder.join("docs/plan.md"), "the plan\n");
        write(
            &folder.join(".claude/scheduled_tasks.json"),
            &json!({"tasks": [
                {"id": "c1", "cron": "0 9 * * *", "prompt": "standup", "createdBySessionId": sid,
                 "createdInProject": folder, "recurring": true},
                {"id": "c2", "cron": "0 10 * * *", "prompt": "other's", "createdBySessionId": "someone-else"}
            ]})
            .to_string(),
        );

        let laptop_fake = fake();
        let lf = laptop_fake.dir.path();
        let cfg = lf.join("config");
        let transcript = cfg
            .join("projects")
            .join(pooltime::fleet::agent::moves::conversation::slug(&folder))
            .join(format!("{sid}.jsonl"));
        let rows = [
            json!({"type": "user", "uuid": "u1", "sessionId": sid, "cwd": folder, "message": {"role": "user", "content": "work on it"}}),
            json!({"type": "assistant", "uuid": "a1", "sessionId": sid, "cwd": folder, "message": {"role": "assistant", "content": [{"type": "text", "text": "on it"}]}}),
        ];
        write(
            &transcript,
            &rows.iter().map(|r| format!("{r}\n")).collect::<String>(),
        );
        write(
            &cfg.join("jobs").join(&job).join("state.json"),
            &json!({"sessionId": sid, "name": "feat work", "state": "done", "cwd": folder})
                .to_string(),
        );
        let row = |pid: bool| {
            let mut r = json!({"id": job, "sessionId": sid, "name": "feat work", "cwd": folder,
                               "kind": "background", "state": "done"});
            if pid {
                r["pid"] = json!(4242);
                r["status"] = json!("idle");
            }
            json!([r]).to_string()
        };
        std::fs::write(lf.join("agents.json"), row(true)).unwrap();
        std::fs::write(lf.join("agents-idle.json"), row(true)).unwrap();
        std::fs::write(lf.join("agents-stopped.json"), row(false)).unwrap();
        std::fs::write(lf.join("agents-removed.json"), "[]").unwrap();
        // The message as the session's next user row, then its answer.
        let asked = json!({"type": "user", "uuid": "u2", "sessionId": sid, "message": {"role": "user",
            "content": "This session is about to move to another machine. Finish or stop the current step."}});
        let answer = json!({"type": "assistant", "uuid": "a2", "sessionId": sid, "message": {"role": "assistant",
            "content": [{"type": "text", "text": "Handover: nothing was running"}]}});
        std::fs::write(lf.join("answer"), format!("{asked}\n{answer}\n")).unwrap();
        std::fs::write(lf.join("transcript"), transcript.to_str().unwrap()).unwrap();
        let mini_fake = fake();
        std::fs::write(mini_fake.dir.path().join("agents.json"), "[]").unwrap();

        let dir = Arc::new(tempfile::tempdir().unwrap());
        let settings = Settings {
            stale_after,
            uploads: Some(UploadSettings::under(dir.path().join("uploads"))),
            moves_dir: Some(dir.path().to_path_buf()),
            move_timing: MoveTiming {
                tick: Duration::from_millis(200),
                resend: Duration::from_secs(1),
            },
            ..Settings::default()
        };
        let server = Server::start_with(dir, 0, settings);
        let mut machines = Vec::new();
        for (name, f, r, location) in [
            ("laptop", laptop_fake, &repo, MachineLocation::Local),
            ("mini-1", mini_fake, &mini_repo, MachineLocation::Remote),
        ] {
            let fleet = tempfile::tempdir().unwrap();
            let mut cfg = join_and_configure(&server, name, &f, fleet.path(), r).await;
            cfg.location = Some(location);
            cfg.save(fleet.path()).unwrap();
            // Reports (heartbeats too) well inside the shortest `stale_after` used here, so a
            // running agent never looks offline on a loaded machine.
            cfg.report_every = REPORT_EVERY;
            let mut m = Machine {
                fake: f,
                fleet,
                cfg,
                agent: None,
            };
            m.start();
            machines.push(m);
        }
        let mini = machines.pop().unwrap();
        let laptop = machines.pop().unwrap();
        let view = View::new(&server).await;
        let rig = Rig {
            _tmp: tmp,
            server: Some(server),
            view,
            sid: sid.to_owned(),
            job,
            repo,
            folder,
            mini_repo,
            laptop,
            mini,
        };
        until(
            "both agents report",
            MOVE_WAIT,
            Duration::from_millis(100),
            async || {
                let snap = rig.view.snapshot().await?;
                let online = |n: &str| snap.machines.iter().any(|m| m.name == n && m.online);
                let can_move = snap
                    .machines
                    .iter()
                    .filter(|m| m.capabilities.iter().any(|c| c == "move"))
                    .count();
                let listed = snap
                    .sessions
                    .iter()
                    .any(|s| s.machine == "laptop" && s.info.session_id == rig.sid);
                (online("laptop") && online("mini-1") && can_move == 2 && listed).then_some(())
            },
        )
        .await;
        rig
    }

    /// `POST /fleet/v1/sessions/<sid>/move`: the move's id.
    async fn ask_move(&self, body: Value) -> String {
        let r = self
            .view
            .req("POST", &format!("/fleet/v1/sessions/{}/move", self.sid))
            .json(&body)
            .send()
            .await
            .unwrap();
        let code = r.status().as_u16();
        let out: Value = r.json().await.unwrap();
        assert_eq!(code, 202, "{out}");
        assert_eq!(out["to"], "mini-1", "{out}");
        out["move_id"].as_str().unwrap().to_owned()
    }

    /// Ask for the move with `body`, then stop the mini once its check has passed (it still
    /// counts online for a while): the move goes on without it until the unpack.
    async fn ask_move_then_stop_mini(&mut self, body: Value) -> String {
        let id = self.ask_move(body).await;
        self.wait_for("the check passed", &id, |r| r["state"] != "checking")
            .await;
        self.mini.stop().await;
        id
    }

    /// `POST /fleet/v1/sessions/<sid>/move` with `"check": true`: the check's status code and
    /// record.
    async fn check_move(&self) -> (u16, Value) {
        let r = self
            .view
            .req("POST", &format!("/fleet/v1/sessions/{}/move", self.sid))
            .json(&json!({"to": "mini-1", "check": true}))
            .send()
            .await
            .unwrap();
        (r.status().as_u16(), r.json().await.unwrap())
    }

    async fn record(&self, id: &str) -> Option<Value> {
        let r = self
            .view
            .req("GET", &format!("/fleet/v1/moves/{id}"))
            .send()
            .await
            .ok()?;
        if !r.status().is_success() {
            return None;
        }
        r.json().await.ok()
    }

    /// The server's record of move `id` once `ok` holds for it.
    async fn wait_for(&self, what: &str, id: &str, ok: impl Fn(&Value) -> bool) -> Value {
        let deadline = std::time::Instant::now() + MOVE_WAIT;
        let mut last = Value::Null;
        loop {
            if let Some(rec) = self.record(id).await {
                if ok(&rec) {
                    return rec;
                }
                last = rec;
            }
            assert!(
                std::time::Instant::now() < deadline,
                "timed out waiting for {what}; the move: {last}"
            );
            tokio::time::sleep(Duration::from_millis(100)).await;
        }
    }

    async fn wait_state(&self, id: &str, state: &str) -> Value {
        let rec = self
            .wait_for(&format!("move {state}"), id, |r| {
                r["state"] == state || matches!(r["state"].as_str(), Some("failed" | "aborted"))
            })
            .await;
        assert_eq!(rec["state"], state, "{rec}");
        rec
    }

    /// The server holds the source's whole pack.
    async fn wait_uploaded(&self, id: &str) -> Value {
        self.wait_for("the pack uploaded", id, |r| r["uploaded_at"].is_string())
            .await
    }

    /// Where the session moves to on the mini: a worktree with the name it had on the laptop.
    fn mini_folder(&self) -> PathBuf {
        self.mini_repo.join(".claude/worktrees").join("feat")
    }

    /// The `claude --bg --resume` calls on the mini.
    fn resumes(&self) -> Vec<(PathBuf, String)> {
        let prefix = format!("--bg --resume {} --name=", self.sid);
        self.mini
            .calls()
            .into_iter()
            .filter(|(_, a)| a.starts_with(&prefix))
            .collect()
    }

    fn moved_refs(&self) -> String {
        git(
            &self.repo,
            &[
                "for-each-ref",
                "--format=%(refname)",
                &format!("refs/pooltime/moved/{}/", self.sid),
            ],
        )
    }

    /// The move is over and the session runs on the mini, its work there; the laptop removed
    /// its job and worktree, kept the work in a ref, and its main checkout is as it was.
    fn assert_moved(&self, main_before: &BTreeMap<PathBuf, Vec<u8>>) {
        let wt = self.mini_folder();
        let resumes = self.resumes();
        assert_eq!(resumes.len(), 1, "{:?}", self.mini.calls());
        assert_eq!(resumes[0].0.canonicalize().unwrap(), wt);
        let state = read(
            &self
                .mini
                .config()
                .join("jobs")
                .join(&self.job)
                .join("state.json"),
        );
        assert!(state.contains(&self.sid), "{state}");
        // The work in progress, unstaged; the ignored plan.
        assert_eq!(read(&wt.join("README.md")), "hello, moved\n");
        assert_eq!(git(&wt, &["diff", "--name-only"]), "README.md");
        assert_eq!(git(&wt, &["diff", "--cached", "--name-only"]), "");
        assert_eq!(read(&wt.join("docs/plan.md")), "the plan\n");
        // The conversation, under the new folder.
        let moved = self
            .mini
            .config()
            .join("projects")
            .join(pooltime::fleet::agent::moves::conversation::slug(&wt))
            .join(format!("{}.jsonl", self.sid));
        assert!(read(&moved).contains("work on it"));
        // The session's durable cron, same id, in the new folder; not the other session's.
        let tasks: Value =
            serde_json::from_str(&read(&wt.join(".claude/scheduled_tasks.json"))).unwrap();
        let mine: Vec<&Value> = tasks["tasks"]
            .as_array()
            .unwrap()
            .iter()
            .filter(|t| t["createdBySessionId"] == self.sid.as_str())
            .collect();
        assert_eq!(mine.len(), 1, "{tasks}");
        assert_eq!(mine[0]["id"], "c1");
        assert_eq!(mine[0]["cron"], "0 9 * * *");
        assert_eq!(mine[0]["createdInProject"], wt.to_str().unwrap());

        let args = self.laptop.args();
        let at = |p: &str| {
            args.iter()
                .position(|a| a.starts_with(p))
                .unwrap_or_else(|| panic!("no {p} in {args:?}"))
        };
        assert!(at(&format!("stop {}", self.job)) < at(&format!("rm {}", self.job)));
        assert!(!self.folder.exists(), "the laptop's worktree went");
        assert!(!self.moved_refs().is_empty(), "the moved work is kept");
        assert_eq!(
            &files(&self.repo),
            main_before,
            "the laptop's main checkout"
        );
    }
}

#[tokio::test]
async fn moves_a_session_between_two_agents() {
    let mut rig = Rig::new(
        "c0ffee01-1111-4222-8333-444455556666",
        Duration::from_secs(15),
    )
    .await;
    let main_before = files(&rig.repo);
    let id = rig.ask_move(json!({"to": "@remote"})).await;
    let rec = rig.wait_state(&id, "done").await;
    rig.assert_moved(&main_before);
    // Both machines checked it first, and said where it would go.
    assert_eq!(rec["check"], true, "{rec}");
    assert_eq!(rec["survey"]["worktree"], "feat", "{rec}");
    let texts: Vec<&str> = rec["findings"]
        .as_array()
        .unwrap()
        .iter()
        .filter_map(|f| f["text"].as_str())
        .collect();
    assert!(
        texts.iter().any(|t| t.ends_with(".claude/worktrees/feat")),
        "{rec}"
    );
    // It was told to wind down first, and its handover reached the moved session.
    let args = rig.laptop.args();
    assert!(
        args.iter()
            .position(|a| a == &format!("respawn {}", rig.job))
            < args.iter().position(|a| a == &format!("stop {}", rig.job)),
        "{args:?}"
    );
    assert!(
        rig.resumes()[0]
            .1
            .contains("Your handover was: Handover: nothing was running"),
        "{:?}",
        rig.resumes()
    );
    // The mini holds the session now.
    until(
        "the mini lists the session",
        MOVE_WAIT,
        Duration::from_millis(100),
        async || {
            let snap = rig.view.snapshot().await?;
            snap.sessions
                .iter()
                .any(|s| {
                    s.info.session_id == rig.sid
                        && s.machine == "mini-1"
                        && s.info.moved_from.as_deref() == Some("laptop")
                })
                .then_some(())
        },
    )
    .await;
    rig.laptop.stop().await;
    rig.mini.stop().await;
}

#[tokio::test]
async fn abort_before_commit_restores_source() {
    let mut rig = Rig::new(
        "c0ffee02-1111-4222-8333-444455556666",
        // Long enough that the stopped mini still counts online until the abort, however long
        // a loaded machine takes to get the source to its upload.
        Duration::from_secs(90),
    )
    .await;
    let main_before = files(&rig.repo);
    // The mini is gone once it passed the check, before it hears of the unpack (still counted
    // online for a while), so the move waits for it after the upload.
    let id = rig
        .ask_move_then_stop_mini(json!({"to": "mini-1", "force": true}))
        .await;
    rig.wait_uploaded(&id).await;
    let r = rig
        .view
        .req("POST", &format!("/fleet/v1/moves/{id}/abort"))
        .send()
        .await
        .unwrap();
    assert_eq!(r.status(), 200);
    rig.wait_state(&id, "aborted").await;

    // The laptop runs the session again, as it was, and keeps nothing of the move.
    let args = rig.laptop.args();
    let stop = args.iter().position(|a| a == &format!("stop {}", rig.job));
    let respawn = args
        .iter()
        .position(|a| a == &format!("respawn {}", rig.job));
    assert!(stop.is_some() && respawn > stop, "{args:?}");
    assert!(!args.iter().any(|a| a.starts_with("rm")), "{args:?}");
    assert_eq!(read(&rig.folder.join("README.md")), "hello, moved\n");
    assert_eq!(read(&rig.folder.join("docs/plan.md")), "the plan\n");
    assert!(read(&rig.folder.join(".claude/scheduled_tasks.json")).contains("\"c1\""));
    let moving = git(&rig.repo, &["for-each-ref", "refs/pooltime/"]);
    assert_eq!(moving, "", "no move ref is left");
    assert_eq!(files(&rig.repo), main_before);
    let snap = rig.view.snapshot().await.unwrap();
    let row = snap
        .sessions
        .iter()
        .find(|s| s.info.session_id == rig.sid)
        .unwrap();
    assert_eq!(row.machine, "laptop");

    // The mini, back, is told too: it never starts the session nor keeps a copy.
    rig.mini.start();
    // Whichever comes first (the unpack, whose pack is gone, or the abort), the abort ends it
    // as aborted.
    let step = until(
        "the mini ends its side",
        MOVE_WAIT,
        Duration::from_millis(100),
        async || {
            let rec = rig.mini.record(&id)?;
            let step = rec["step"].as_str()?.to_owned();
            matches!(step.as_str(), "aborted" | "failed").then_some(step)
        },
    )
    .await;
    assert_eq!(step, "aborted");
    assert!(rig.resumes().is_empty(), "{:?}", rig.mini.calls());
    assert!(!rig.mini_folder().exists());
    rig.laptop.stop().await;
    rig.mini.stop().await;
}

#[tokio::test]
async fn source_offline_after_upload_still_completes() {
    let mut rig = Rig::new("c0ffee03-1111-4222-8333-444455556666", OFFLINE_STALE_AFTER).await;
    let main_before = files(&rig.repo);
    // The session starts on the mini only once the laptop is offline (stale after 3 s; the
    // resume waits 8 s, leaving 5 s for a loaded machine): the finish can't reach it.
    std::fs::write(rig.mini.fake.dir.path().join("resume-delay"), "8").unwrap();
    let id = rig.ask_move(json!({"to": "@remote", "force": true})).await;
    rig.wait_uploaded(&id).await;
    rig.laptop.stop().await;
    until(
        "the laptop offline",
        MOVE_WAIT,
        Duration::from_millis(100),
        async || {
            let snap = rig.view.snapshot().await?;
            snap.machines
                .iter()
                .any(|m| m.name == "laptop" && !m.online)
                .then_some(())
        },
    )
    .await;
    let rec = rig.record(&id).await.unwrap();
    assert!(
        !matches!(rec["state"].as_str(), Some("running" | "done")),
        "the mini is still starting it: {rec}"
    );
    let rec = rig.wait_state(&id, "running").await;
    assert_eq!(rec["source_done"], false, "{rec}");
    assert_eq!(rig.resumes().len(), 1);
    // Nothing went on the laptop while it was away.
    assert!(rig.folder.is_dir());
    assert!(!rig.laptop.args().iter().any(|a| a.starts_with("rm")));

    // Back, it is told to finish.
    rig.laptop.start();
    rig.wait_state(&id, "done").await;
    rig.assert_moved(&main_before);
    rig.laptop.stop().await;
    rig.mini.stop().await;
}

#[tokio::test]
async fn server_restart_mid_move_resumes() {
    let mut rig = Rig::new(
        "c0ffee04-1111-4222-8333-444455556666",
        Duration::from_secs(15),
    )
    .await;
    let main_before = files(&rig.repo);
    // The mini doesn't take the unpack before the restart (it is still counted online): the
    // restarted server, reading the move back, has to send it again.
    let id = rig
        .ask_move_then_stop_mini(json!({"to": "@remote", "force": true}))
        .await;
    rig.wait_uploaded(&id).await;
    let server = rig.server.take().unwrap().restart();
    rig.server = Some(server);
    let rec = rig.wait_for("the server back", &id, |_| true).await;
    assert_eq!(rec["state"], "uploaded", "kept across the restart: {rec}");
    rig.mini.start();
    rig.wait_state(&id, "done").await;
    rig.assert_moved(&main_before);
    rig.laptop.stop().await;
    rig.mini.stop().await;
}

#[tokio::test]
async fn a_check_that_fails_leaves_the_session_untouched_and_a_dry_run_moves_nothing() {
    let mut rig = Rig::new(
        "c0ffee05-1111-4222-8333-444455556666",
        Duration::from_secs(15),
    )
    .await;
    let main_before = files(&rig.repo);
    // A dry run: both machines answer, nothing is moved or said to the session.
    let (code, rec) = rig.check_move().await;
    assert_eq!(code, 200, "{rec}");
    assert_eq!(rec["state"], "done", "{rec}");
    assert_eq!(rec["check_only"], true, "{rec}");
    assert!(
        rec["findings"]
            .as_array()
            .unwrap()
            .iter()
            .all(|f| f["blocking"] != true),
        "{rec}"
    );
    assert!(rig.mini.record(rec["id"].as_str().unwrap()).is_none());
    assert!(rig.laptop.record(rec["id"].as_str().unwrap()).is_none());

    // The checkout mid rebase: the move fails at its check, before the session is told.
    let gitdir = git(
        &rig.folder,
        &["rev-parse", "--path-format=absolute", "--git-dir"],
    );
    std::fs::create_dir_all(Path::new(&gitdir).join("rebase-merge")).unwrap();
    let id = rig.ask_move(json!({"to": "mini-1"})).await;
    let rec = rig.wait_state(&id, "failed").await;
    assert_eq!(rec["state"], "failed", "{rec}");
    let error = rec["error"].as_str().unwrap();
    assert!(error.contains("middle of a rebase"), "{error}");
    // The dry run says the same, and the session was never wound down, stopped or packed.
    let (_, dry) = rig.check_move().await;
    assert_eq!(dry["state"], "failed", "{dry}");
    let args = rig.laptop.args();
    assert!(
        !args
            .iter()
            .any(|a| a.starts_with("respawn") || a.starts_with("stop") || a.starts_with("rm")),
        "{args:?}"
    );
    assert!(
        rig.laptop.record(&id).is_none(),
        "the source never started it"
    );
    assert_eq!(files(&rig.repo), main_before);
    std::fs::remove_dir_all(Path::new(&gitdir).join("rebase-merge")).unwrap();
    rig.laptop.stop().await;
    rig.mini.stop().await;
}
