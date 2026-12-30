//! What is decided, and what is done to a fake Claude Code. With the real one: `tests/it/move_e2e/resume.rs`.

use super::*;
use crate::fleet::agent::profiles::fake::FakeProfiles;
use serde_json::{json, Value};

const QUICK: Timing = Timing {
    gap: Duration::from_millis(1),
    look: Duration::from_millis(5),
    beat: Duration::ZERO,
    settle: Duration::from_secs(900),
    ended: Duration::ZERO,
    again: Duration::from_millis(30),
};

/// A running agent, as far as this goes. It ends when dropped.
struct Agent {
    r: Arc<Resumer>,
    task: tokio::task::JoinHandle<()>,
}

impl Drop for Agent {
    fn drop(&mut self) {
        self.task.abort();
    }
}

struct Machine {
    f: FakeProfiles,
    set: Arc<ProfileSet>,
    /// Every session: its job, and its process while it has one.
    rows: Vec<(String, Option<u32>)>,
}

fn sid(job: &str) -> String {
    format!("{job}-0000-4000-8000-00000000000a")
}

impl Machine {
    /// With a session in a turn for each of `jobs`.
    fn new(jobs: &[&str]) -> Machine {
        let f = FakeProfiles::new(&[".claude-a"]);
        let set = Arc::new(f.set());
        let rows = jobs.iter().map(|j| ((*j).to_owned(), Some(7))).collect();
        let m = Machine { f, set, rows };
        for j in jobs {
            m.job(j, json!({"state": "working", "tempo": "active"}));
        }
        m.list();
        m
    }

    fn dir(&self) -> PathBuf {
        self.f.root().join("fleet")
    }

    fn job_dir(&self, job: &str) -> PathBuf {
        self.f.dir(0).join("jobs").join(job)
    }

    /// The job's file, with `more` in it.
    fn job(&self, job: &str, more: Value) {
        let mut v = json!({"sessionId": sid(job), "name": job});
        v.as_object_mut()
            .unwrap()
            .extend(more.as_object().unwrap().clone());
        std::fs::create_dir_all(self.job_dir(job)).unwrap();
        std::fs::write(self.job_dir(job).join("state.json"), v.to_string()).unwrap();
    }

    fn list(&self) {
        let rows: Vec<Value> = (self.rows.iter())
            .map(|(job, pid)| {
                let mut v = json!({"id": job, "sessionId": sid(job), "name": job, "kind": "background",
                    "cwd": self.f.root()});
                if let Some(pid) = pid {
                    v["pid"] = json!(pid);
                    v["status"] = json!("busy");
                }
                v
            })
            .collect();
        std::fs::write(self.f.dir(0).join("agents.json"), json!(rows).to_string()).unwrap();
    }

    /// Whether each session has a process now.
    fn all_run(&mut self, pid: Option<u32>) {
        self.rows.iter_mut().for_each(|r| r.1 = pid);
        self.list();
    }

    fn agent(&self) -> Agent {
        self.agent_that_is(true)
    }

    fn agent_that_is(&self, on: bool) -> Agent {
        let r = Resumer::start(&self.dir(), "mini-1", on, &self.set, QUICK);
        let (it, set) = (r.clone(), self.set.clone());
        let task = tokio::spawn(async move { it.drive(&set).await });
        Agent { r, task }
    }

    async fn look(&self, a: &Agent) {
        let l = self.set.list().await;
        assert!(l.failed.is_empty());
        a.r.look(&self.set, &l.sessions, &l.failed);
    }

    /// The machine goes down as it is, and comes back with nothing running.
    fn reboot(&mut self) {
        let file = self.dir().join(RUNNING);
        let mut v: Value = read(&file).unwrap();
        v["boot"] = json!("another");
        std::fs::write(file, v.to_string()).unwrap();
        self.all_run(None);
    }

    /// Time in which something could happen that must not.
    async fn wait(&self) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    fn step(&self, job: &str) -> Option<(Step, String)> {
        let all = Restart::load(&self.dir())?.sessions;
        let r = all.into_iter().find(|r| r.session == sid(job))?;
        Some((r.step, r.why.unwrap_or_default()))
    }

    /// The server answers, and `job` comes to `step`: why.
    async fn until(&self, a: &Agent, job: &str, step: Step) -> String {
        a.r.reached();
        for _ in 0..3000 {
            if let Some((_, why)) = self.step(job).filter(|(s, _)| *s == step) {
                return why;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        panic!("{job} is {:?}, not {step:?}", self.step(job));
    }

    /// `job` was started `n` times, and no start is under way.
    async fn started(&self, job: &str, n: usize) {
        for _ in 0..3000 {
            if self.starts(job) >= n && !lock::is_restarting(&sid(job)) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        assert_eq!(self.starts(job), n);
    }

    fn queued(&self, job: &str) -> String {
        let v: Value = read(&self.job_dir(job).join("state.json")).unwrap();
        v["queuedPrompt"].as_str().unwrap_or_default().to_owned()
    }

    fn starts(&self, job: &str) -> usize {
        let args = format!("respawn {job}");
        self.f.calls().iter().filter(|c| c.args == args).count()
    }
}

#[tokio::test]
async fn it_waits_for_the_server_and_starts_each_once() {
    let mut m = Machine::new(&["aa000001", "aa000002"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.wait().await;
    assert_eq!(m.starts("aa000001"), 0, "the server hasn't answered yet");
    m.until(&r, "aa000001", Step::Resumed).await;
    m.until(&r, "aa000002", Step::Resumed).await;
    m.started("aa000001", 1).await;
    m.started("aa000002", 1).await;
    m.all_run(Some(8));
    m.look(&r).await;
    r.r.reached();
    m.wait().await;
    for j in ["aa000001", "aa000002"] {
        assert_eq!(m.starts(j), 1);
        assert_eq!(
            m.queued(j)
                .matches("[pooltime] mini-1 went down at")
                .count(),
            1
        );
    }
    // The agent alone starts again.
    drop(r);
    let r = m.agent();
    m.look(&r).await;
    r.r.reached();
    m.wait().await;
    assert_eq!((m.starts("aa000001"), m.starts("aa000002")), (1, 1));
}

#[tokio::test]
async fn one_that_goes_down_again_each_time_is_given_up() {
    let mut m = Machine::new(&["aa000003"]);
    m.look(&m.agent()).await;
    for n in 1..=TRIES {
        m.reboot();
        let r = m.agent();
        m.look(&r).await;
        m.until(&r, "aa000003", Step::Resumed).await;
        m.started("aa000003", n).await;
        m.all_run(Some(9));
        m.look(&r).await;
    }
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    let why = m.until(&r, "aa000003", Step::GaveUp).await;
    assert!(why.contains("after each of 3 starts"), "{why}");
    assert_eq!(m.starts("aa000003"), TRIES);

    // One that ran for long enough in between starts anew.
    let mut old = Restart::load(&m.dir()).unwrap();
    old.sessions[0].step = Step::Resumed;
    old.sessions[0].tries = vec![now_ms() - 3_600_000; TRIES];
    write(&m.dir().join(RESUMES), &old);
    drop(r);
    let r = m.agent();
    m.all_run(Some(9));
    m.look(&r).await;
    m.reboot();
    drop(r);
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000003", Step::Resumed).await;
}

#[tokio::test]
async fn one_whose_own_process_keeps_ending_is_given_up() {
    let mut m = Machine::new(&["aa000004"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    for n in 1..=TRIES {
        m.until(&r, "aa000004", Step::Resumed).await;
        m.started("aa000004", n).await;
        // The message was read, and its process is gone again.
        m.job("aa000004", json!({"state": "failed", "tempo": "idle"}));
        m.look(&r).await;
    }
    let (step, why) = m.step("aa000004").unwrap();
    assert_eq!(
        (step, why.contains("ended after each of 3")),
        (Step::GaveUp, true),
        "{why}"
    );
}

#[tokio::test]
async fn what_is_left_and_why() {
    let jobs = ["aa000005", "aa000006", "aa000007", "aa000008", "aa000009"];
    let [stopped, removed, board, idle, moving] = jobs;
    let mut m = Machine::new(&jobs);
    m.job(idle, json!({"state": "done", "tempo": "idle"}));
    m.look(&m.agent()).await;
    m.job(stopped, json!({"state": "stopped"}));
    std::fs::remove_dir_all(m.job_dir(removed)).unwrap();
    m.rows.retain(|(j, _)| j != removed);
    std::fs::create_dir_all(m.job_dir(board).join("tmp")).unwrap();
    std::fs::write(
        m.job_dir(board).join("tmp/board.json"),
        r#"{"v": 1, "questions": []}"#,
    )
    .unwrap();
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    lock::set_moving(&sid(moving), "mini-2");
    r.r.reached();
    m.wait().await;
    for (job, why) in [
        (stopped, "stopped"),
        (removed, "removed, or moved to another machine"),
        (board, "an assistant, which something else keeps up"),
        (idle, "finished"),
    ] {
        assert_eq!(m.step(job), Some((Step::Left, why.into())));
    }
    let said = Restart::load(&m.dir()).unwrap().summary();
    assert!(
        said.contains("1 still to come, 4 left (1 an assistant, "),
        "{said}"
    );
    // Waits for the end of its move, which takes its job away.
    assert_eq!(
        m.step(moving),
        Some((Step::Waiting, "it is moving to mini-2".into()))
    );
    std::fs::remove_dir_all(m.job_dir(moving)).unwrap();
    lock::clear_moving(&sid(moving));
    m.until(&r, moving, Step::Left).await;
    assert!(jobs.iter().all(|j| m.starts(j) == 0));
}

#[tokio::test]
async fn an_agent_that_ended_while_it_sent_sends_nothing_twice() {
    let mut m = Machine::new(&["aa00000a"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa00000a", Step::Resumed).await;
    // As it was noted right before.
    let mut old = Restart::load(&m.dir()).unwrap();
    old.sessions[0].step = Step::Sending;
    write(&m.dir().join(RESUMES), &old);
    drop(r);
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa00000a", Step::Resumed).await;
    assert_eq!(m.queued("aa00000a").matches("[pooltime]").count(), 1);
}

#[tokio::test]
async fn with_only_the_agent_away_what_runs_is_left_alone() {
    let mut m = Machine::new(&["aa00000b", "aa00000c"]);
    m.look(&m.agent()).await;
    // One runs on, another was started again by something else.
    m.rows[1].1 = Some(8);
    m.list();
    let r = m.agent();
    m.look(&r).await;
    r.r.reached();
    m.wait().await;
    assert_eq!(Restart::load(&m.dir()), None);
    // A listing that failed says nothing, and nothing is written over.
    m.reboot();
    drop(r);
    let r = m.agent();
    r.r.look(&m.set, &[], &["claude-a".into()]);
    r.r.reached();
    m.wait().await;
    assert_eq!(Restart::load(&m.dir()), None);
    m.look(&r).await;
    m.until(&r, "aa00000b", Step::Resumed).await;
}

#[tokio::test]
async fn off_it_writes_nothing_down_and_starts_nothing() {
    let mut m = Machine::new(&["aa00000d"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent_that_is(false);
    m.look(&r).await;
    r.r.reached();
    m.wait().await;
    assert_eq!(m.starts("aa00000d"), 0);
    assert!(!m.dir().join(RUNNING).exists());
    assert_eq!(Restart::load(&m.dir()), None);
}

#[test]
fn a_boot_has_an_id_and_a_time() {
    let (id, at) = this_boot();
    assert_eq!(this_boot().0, id);
    assert!(!id.is_empty());
    assert!(at.is_some_and(|at| at > 0 && at < now_ms()));
}
