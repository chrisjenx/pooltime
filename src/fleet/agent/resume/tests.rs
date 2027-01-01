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

type Taken = Arc<Mutex<Vec<String>>>;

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

    /// Its Claude Code gives words to a session while that has a process. What it gave.
    fn serves(&mut self) -> Taken {
        let (sock, file) = (self.f.root().join("s"), self.f.dir(0).join("agents.json"));
        let taken = crate::fleet::claude::reply::fake_service(&sock, move |job, _| {
            let rows: Vec<Value> = read(&file).unwrap_or_default();
            rows.iter().any(|r| r["id"] == job && r["pid"].is_number())
        });
        let mut cli = self.f.base();
        cli.set_control_socket(sock);
        self.set = Arc::new(ProfileSet::new(&self.f.cfg(), &cli, &self.f.home()).unwrap());
        taken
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

    /// List `job` alone among those that changed: its process, and what Claude Code calls it.
    fn rows_as(&self, job: &str, pid: Option<u32>, status: &str, state: &str) {
        let file = self.f.dir(0).join("agents.json");
        let mut rows: Vec<Value> = read(&file).unwrap();
        let row = rows.iter_mut().find(|r| r["id"] == job).unwrap();
        row["state"] = json!(state);
        let v = row.as_object_mut().unwrap();
        v.remove("pid");
        v.remove("status");
        if let Some(pid) = pid {
            v.insert("pid".into(), json!(pid));
            v.insert("status".into(), json!(status));
        }
        std::fs::write(file, json!(rows).to_string()).unwrap();
        let file = self.job_dir(job).join("state.json");
        let mut v: Value = read(&file).unwrap();
        (v["state"], v["tempo"]) = (json!(state), json!("idle"));
        std::fs::write(file, v.to_string()).unwrap();
    }

    /// `job` is done, and something of `kind` still runs in the background.
    fn at_work(&self, job: &str, kind: &str, pid: Option<u32>) {
        let talk = Some(self.talk_of(job)).filter(|t| t.exists());
        self.job(
            job,
            json!({"linkScanPath": talk, "inFlight": {"tasks": 1, "queued": 0, "kinds": [kind]}}),
        );
        self.rows_as(job, pid, "busy", "done");
    }

    fn none_run(&self) {
        let file = self.f.dir(0).join("agents.json");
        let mut rows: Vec<Value> = read(&file).unwrap();
        for r in &mut rows {
            r.as_object_mut().unwrap().remove("pid");
        }
        std::fs::write(file, json!(rows).to_string()).unwrap();
    }

    /// A line in the log of Claude Code's service.
    fn logged(&self, what: &str) {
        use std::io::Write;
        let file = self.f.dir(0).join("daemon.log");
        let mut f = std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .open(file)
            .unwrap();
        let at = time::OffsetDateTime::from_unix_timestamp_nanos(now_ms() as i128 * 1_000_000);
        let form = &time::format_description::well_known::Rfc3339;
        writeln!(f, "[{}] [bg] bg {what}", at.unwrap().format(form).unwrap()).unwrap();
    }

    /// Claude Code's service starts it, and takes over what it had left.
    fn took(&self, job: &str) {
        self.logged(&format!("claimed-spare {job} (fleet)"));
        let _ = std::fs::remove_file(self.job_dir(job).join("adopt.json"));
    }

    /// Claude Code's service ends its process after an idle hour.
    fn retired(&self, job: &str) {
        self.logged(&format!("retire {job}: settled, idle 60m"));
        self.logged(&format!("settled {job} (done)"));
    }

    fn talk_of(&self, job: &str) -> PathBuf {
        let dir = self.f.dir(0).join("projects/p");
        dir.join(format!("{}.jsonl", sid(job)))
    }

    fn agent(&self) -> Agent {
        self.agent_that_is(true)
    }

    fn agent_that_is(&self, on: bool) -> Agent {
        self.agent_with(on, QUICK)
    }

    fn agent_with(&self, on: bool, timing: Timing) -> Agent {
        let r = Resumer::start(&self.dir(), "mini-1", on, &self.set, timing);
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
        for file in [file, self.dir().join(RESUMES)] {
            if let Some(mut v) = read::<Value>(&file) {
                v["boot"] = json!("another");
                std::fs::write(file, v.to_string()).unwrap();
            }
        }
        self.all_run(None);
    }

    /// Time in which something could happen that must not.
    async fn wait(&self) {
        tokio::time::sleep(Duration::from_millis(300)).await;
    }

    fn of(&self, job: &str) -> Option<Resume> {
        let all = Restart::load(&self.dir())?.sessions;
        all.into_iter().find(|r| r.session == sid(job))
    }

    fn step(&self, job: &str) -> Option<(Step, Option<Reason>)> {
        self.of(job).map(|r| (r.step, r.why))
    }

    /// Change what is kept of `job`.
    fn edit(&self, job: &str, change: impl Fn(&mut Resume)) {
        let mut all = Restart::load(&self.dir()).unwrap();
        let r = all.sessions.iter_mut().find(|r| r.session == sid(job));
        change(r.unwrap());
        write(&self.dir().join(RESUMES), &all);
    }

    /// The conversation of `job`: each row's time (Unix ms) and the row.
    fn talked(&self, job: &str, rows: &[(u64, Value)]) {
        let dir = self.f.dir(0).join("projects/p");
        std::fs::create_dir_all(&dir).unwrap();
        let row = |(at, v): &(u64, Value)| {
            let at = time::OffsetDateTime::from_unix_timestamp_nanos(*at as i128 * 1_000_000);
            let mut v = v.clone();
            let form = &time::format_description::well_known::Rfc3339;
            v["timestamp"] = json!(at.unwrap().format(form).unwrap());
            format!("{v}\n")
        };
        let text: String = rows.iter().map(row).collect();
        let file = dir.join(format!("{}.jsonl", sid(job)));
        std::fs::write(&file, text).unwrap();
        self.job(job, json!({"state": "failed", "linkScanPath": file}));
    }

    /// What the agent makes of `r` now.
    async fn seen(&self, a: &Agent, r: &Resume) -> Seen {
        let p = self.set.get(&r.was.profile).unwrap();
        a.r.look_at(p, r, now_ms()).await.unwrap()
    }

    /// The server answers, and `job` comes to `step`: why.
    async fn until(&self, a: &Agent, job: &str, step: Step) -> Option<Reason> {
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
    assert_eq!(why, Some(Reason::WentDown));
    assert_eq!(m.starts("aa000003"), TRIES);

    // One that ran for long enough in between starts anew.
    drop(r);
    m.edit("aa000003", |r| {
        r.step = Step::Resumed;
        r.tries = vec![now_ms() - 3_600_000; TRIES];
    });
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
        let again = m.queued("aa000004").contains("told so once already");
        assert_eq!(again, n > 1);
        // The message was read, and its process is gone again.
        m.job("aa000004", json!({"state": "failed", "tempo": "idle"}));
        m.look(&r).await;
    }
    assert_eq!(
        m.step("aa000004"),
        Some((Step::GaveUp, Some(Reason::Ended)))
    );
    // A message starts it after all.
    m.all_run(Some(9));
    m.look(&r).await;
    assert_eq!(m.step("aa000004"), Some((Step::Resumed, None)));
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
    let plist = m.f.root().join("Library/LaunchAgents");
    std::fs::create_dir_all(&plist).unwrap();
    std::fs::write(plist.join("dev.pooltime.assistants-keep.plist"), "").unwrap();
    crate::config::set_thread_home(Some(m.f.root().to_owned()));
    let r = m.agent();
    crate::config::set_thread_home(None);
    m.look(&r).await;
    lock::set_moving(&sid(moving), "mini-2");
    r.r.reached();
    m.wait().await;
    for (job, why) in [
        (stopped, Reason::Stopped),
        (removed, Reason::Removed),
        (board, Reason::Kept),
        (idle, Reason::Finished),
    ] {
        assert_eq!(m.step(job), Some((Step::Left, Some(why))));
    }
    let said = Restart::load(&m.dir()).unwrap().summary();
    assert!(
        said.contains("1 still to come, 4 left (1 finished, 1 stopped, "),
        "{said}"
    );
    // Waits for the end of its move, which takes its job away.
    assert_eq!(m.step(moving), Some((Step::Waiting, Some(Reason::Moving))));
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
    drop(r);
    m.edit("aa00000a", |r| {
        r.step = Step::Sending;
        r.heard = false;
    });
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

#[tokio::test]
async fn another_start_of_the_agent_decides_nothing_again() {
    let mut m = Machine::new(&["aa000010", "aa000011"]);
    m.job("aa000011", json!({"state": "done", "tempo": "idle"}));
    m.look(&m.agent()).await;
    let running = std::fs::read(m.dir().join(RUNNING)).unwrap();
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000010", Step::Resumed).await;
    m.started("aa000010", 1).await;
    // Claude Code's service, which is up by now, clears what it said of all of them.
    for j in ["aa000010", "aa000011"] {
        m.job(j, json!({"state": "failed", "tempo": "idle"}));
    }
    drop(r);
    // The agent ended before it wrote down what runs since.
    std::fs::write(m.dir().join(RUNNING), running).unwrap();
    m.rows[0].1 = Some(8);
    m.list();
    for _ in 0..2 {
        let r = m.agent();
        m.look(&r).await;
        r.r.reached();
        m.wait().await;
    }
    assert_eq!(m.starts("aa000010"), 1);
    assert_eq!(m.starts("aa000011"), 0);
    assert_eq!(
        m.step("aa000011"),
        Some((Step::Left, Some(Reason::Finished)))
    );
}

#[tokio::test]
async fn one_that_did_what_it_was_started_for_is_not_started_again() {
    let mut m = Machine::new(&["aa000012"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000012", Step::Resumed).await;
    m.started("aa000012", 1).await;
    m.job("aa000012", json!({"state": "done", "tempo": "idle"}));
    m.rows[0].1 = Some(8);
    std::fs::write(
        m.f.dir(0).join("agents.json"),
        json!([{"id": "aa000012", "sessionId": sid("aa000012"), "name": "n", "kind": "background",
            "cwd": m.f.root(), "pid": 8, "status": "idle"}])
        .to_string(),
    )
    .unwrap();
    m.look(&r).await;
    m.all_run(None);
    m.talked("aa000012", &[(now_ms() + 1, answered("done"))]);
    m.job(
        "aa000012",
        json!({"state": "working", "tempo": "idle", "linkScanPath": m.talk_of("aa000012")}),
    );
    m.look(&r).await;
    m.wait().await;
    assert_eq!(m.starts("aa000012"), 1);
    assert!(m.of("aa000012").unwrap().settled);
}

/// It looks idle before it has read its message, or `done`, as it was before.
#[tokio::test]
async fn one_whose_process_ends_before_it_has_read_its_message_is_tried_again() {
    for state in ["working", "done"] {
        let mut m = Machine::new(&["aa00002b"]);
        m.look(&m.agent()).await;
        m.reboot();
        let r = m.agent();
        m.look(&r).await;
        m.until(&r, "aa00002b", Step::Resumed).await;
        m.started("aa00002b", 1).await;
        m.rows_as("aa00002b", Some(8), "idle", state);
        m.look(&r).await;
        let now = m.of("aa00002b").unwrap();
        assert!(now.seen && !now.settled, "{state}");
        m.rows_as("aa00002b", None, "idle", state);
        m.look(&r).await;
        assert_eq!(m.of("aa00002b").unwrap().was.what, What::Turn);
        m.until(&r, "aa00002b", Step::Resumed).await;
        m.started("aa00002b", 2).await;
    }
}

/// A session that is done and still has a command in the background, which is the process returned.
async fn waits_for_a_command(m: &Machine, a: &Agent, job: &str) -> std::process::Child {
    m.at_work(job, "local_bash", Some(8));
    m.look(a).await;
    let command = std::process::Command::new("sleep").arg("600").spawn();
    command.unwrap()
}

/// Claude Code ends the process of `job`, whose `commands` run on.
fn put_to_sleep(m: &Machine, job: &str, commands: &[&std::process::Child]) {
    let of = |c: &&std::process::Child| {
        let began = crate::fleet::peers::entry::proc_start(c.id()).unwrap();
        json!({"pid": c.id(), "procStart": began})
    };
    let shells: Vec<Value> = commands.iter().map(of).collect();
    let v = json!({"writtenAtMs": now_ms(), "origin": "exit", "shells": shells});
    std::fs::write(m.job_dir(job).join("adopt.json"), v.to_string()).unwrap();
    m.retired(job);
    m.at_work(job, "local_bash", None);
}

fn end(mut c: std::process::Child) {
    c.kill().unwrap();
    c.wait().unwrap();
}

#[tokio::test]
async fn one_put_to_sleep_goes_on_once_when_its_command_ends() {
    let job = "aa00002c";
    let mut m = Machine::new(&[job]);
    let mut a = m.agent();
    a.r.reached();
    let command = waits_for_a_command(&m, &a, job).await;
    put_to_sleep(&m, job, &[&command]);
    m.look(&a).await;
    m.wait().await;
    m.look(&a).await;
    assert_eq!((m.starts(job), m.step(job)), (0, None), "it runs on");
    // Also when the agent starts again meanwhile.
    drop(a);
    a = m.agent();
    m.look(&a).await;
    a.r.reached();
    m.wait().await;
    assert_eq!((m.starts(job), m.step(job)), (0, None));

    end(command);
    m.look(&a).await;
    m.until(&a, job, Step::Started).await;
    m.started(job, 1).await;
    // Claude Code tells it itself.
    assert_eq!(m.queued(job), "");
    // No restart of the machine, and no news.
    let restart = Restart::load(&m.dir()).unwrap();
    assert!(restart.only_woke());
    assert_eq!(restart.result(now_ms()), None);

    // It goes on, is done, and sleeps for good.
    m.took(job);
    m.talked(job, &[(now_ms() + 1, answered("done"))]);
    m.job(
        job,
        json!({"state": "done", "tempo": "idle", "linkScanPath": m.talk_of(job)}),
    );
    m.rows_as(job, Some(9), "idle", "done");
    m.look(&a).await;
    assert!(m.of(job).unwrap().settled);
    m.retired(job);
    m.all_run(None);
    for _ in 0..3 {
        m.look(&a).await;
        m.wait().await;
    }
    assert_eq!(m.starts(job), 1);
}

#[tokio::test]
async fn one_put_to_sleep_while_the_agent_is_away_waits_as_well() {
    let job = "aa00002d";
    let m = Machine::new(&[job]);
    let a = m.agent();
    let command = waits_for_a_command(&m, &a, job).await;
    drop(a);
    // It was still in the turn that started the command at the last look.
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    v["sessions"][sid(job)]["what"] = json!("turn");
    std::fs::write(&file, v.to_string()).unwrap();
    put_to_sleep(&m, job, &[&command]);
    let a = m.agent();
    m.look(&a).await;
    a.r.reached();
    m.wait().await;
    assert_eq!((m.starts(job), m.step(job)), (0, None));
    end(command);
    m.look(&a).await;
    m.until(&a, job, Step::Started).await;
    m.started(job, 1).await;
}

#[tokio::test]
async fn what_was_stopped_or_had_finished_stays_asleep() {
    let jobs = ["aa00002e", "aa00002f", "aa000030"];
    let [stopped, later, finished] = jobs;
    let m = Machine::new(&jobs);
    let a = m.agent();
    a.r.reached();
    let one = waits_for_a_command(&m, &a, stopped).await;
    let two = waits_for_a_command(&m, &a, later).await;
    m.job(finished, json!({"state": "done", "tempo": "idle"}));
    m.look(&a).await;
    put_to_sleep(&m, later, &[&two]);
    put_to_sleep(&m, stopped, &[&one]);
    m.took(stopped);
    m.logged(&format!("settled {stopped} (killed)"));
    m.retired(finished);
    m.none_run();
    m.look(&a).await;
    // Stopped while it slept.
    crate::fleet::claude::jobfiles::set_stopped(&m.f.dir(0), later);
    end(one);
    end(two);
    for _ in 0..3 {
        m.look(&a).await;
        m.wait().await;
    }
    for job in jobs {
        assert_eq!((m.starts(job), m.step(job)), (0, None), "{job}");
    }
}

/// The machine goes down hours after Claude Code had ended its process: the command is gone with that.
#[tokio::test]
async fn one_that_slept_through_its_wait_goes_on_after_a_power_cut() {
    let job = "aa000031";
    let mut m = Machine::new(&[job]);
    let a = m.agent();
    let command = waits_for_a_command(&m, &a, job).await;
    put_to_sleep(&m, job, &[&command]);
    m.look(&a).await;
    drop(a);
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    let long_ago = json!(now_ms() - 3 * 3_600_000);
    v["sessions"][sid(job)]["gone"] = long_ago;
    std::fs::write(&file, v.to_string()).unwrap();
    // As for a command that an earlier start had taken over.
    m.job(
        job,
        json!({"state": "done", "tempo": "idle", "inFlight": {"tasks": 0, "kinds": []}}),
    );
    end(command);
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    m.until(&a, job, Step::Resumed).await;
    m.started(job, 1).await;
    assert!(m.queued(job).contains("mini-1 went down at"));
}

/// While the agent was away it did all it had to do, and Claude Code ended it after that.
#[tokio::test]
async fn one_that_finished_while_the_agent_was_away_stays_asleep() {
    let jobs = ["aa000038", "aa000039"];
    let [slept, awake] = jobs;
    let m = Machine::new(&jobs);
    let a = m.agent();
    let one = waits_for_a_command(&m, &a, slept).await;
    let two = waits_for_a_command(&m, &a, awake).await;
    put_to_sleep(&m, slept, &[&one]);
    m.look(&a).await;
    drop(a);
    end(one);
    end(two);
    tokio::time::sleep(Duration::from_millis(5)).await;
    m.took(slept);
    for job in jobs {
        m.job(
            job,
            json!({"inFlight": {"tasks": 0, "queued": 0, "kinds": []}}),
        );
        m.rows_as(job, None, "idle", "done");
        m.retired(job);
    }
    let a = m.agent();
    a.r.reached();
    for _ in 0..3 {
        m.look(&a).await;
        m.wait().await;
    }
    for job in jobs {
        assert_eq!((m.starts(job), m.step(job)), (0, None), "{job}");
    }
}

/// Claude Code's file of it says nothing of a command that a start took over.
#[tokio::test]
async fn one_woken_for_one_command_waits_for_the_other() {
    let job = "aa00003a";
    let m = Machine::new(&[job]);
    let a = m.agent();
    a.r.reached();
    let one = waits_for_a_command(&m, &a, job).await;
    let two = waits_for_a_command(&m, &a, job).await;
    put_to_sleep(&m, job, &[&one, &two]);
    m.look(&a).await;
    end(one);
    m.look(&a).await;
    m.until(&a, job, Step::Started).await;
    m.started(job, 1).await;
    m.took(job);
    m.talked(job, &[(now_ms() + 1, answered("one is done"))]);
    m.job(job, json!({"linkScanPath": m.talk_of(job)}));
    m.rows_as(job, Some(9), "idle", "done");
    m.look(&a).await;
    assert!(m.of(job).unwrap().settled);
    put_to_sleep(&m, job, &[&two]);
    m.job(job, json!({"linkScanPath": m.talk_of(job)}));
    m.rows_as(job, None, "idle", "done");
    m.look(&a).await;
    m.wait().await;
    assert_eq!(m.of(job).unwrap().tries.len(), 1);
    end(two);
    m.look(&a).await;
    m.started(job, 2).await;
}

/// Neither before the machine went down nor by its start does Claude Code note the stop.
#[tokio::test]
async fn one_stopped_while_it_slept_stays_so_after_a_power_cut() {
    let (job, due) = ("aa000033", "aa000034");
    let mut m = Machine::new(&[job, due]);
    let a = m.agent();
    let one = waits_for_a_command(&m, &a, job).await;
    let two = waits_for_a_command(&m, &a, due).await;
    put_to_sleep(&m, job, &[&one]);
    put_to_sleep(&m, due, &[&two]);
    m.look(&a).await;
    // The start of this one still waits for the server.
    end(two);
    m.look(&a).await;
    assert_eq!(m.step(due), Some((Step::Waiting, None)));
    for j in [job, due] {
        crate::fleet::claude::jobfiles::set_stopped(&m.f.dir(0), j);
    }
    drop(a);
    end(one);
    tokio::time::sleep(Duration::from_millis(5)).await;
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    a.r.reached();
    m.wait().await;
    for j in [job, due] {
        assert_eq!(m.starts(j), 0, "{j}");
        assert_eq!(m.step(j), Some((Step::Left, Some(Reason::Stopped))), "{j}");
    }
}

/// In a logout Claude Code's service ends as well, and its sessions look stopped in its log.
#[tokio::test]
async fn one_that_ended_in_a_logout_was_not_stopped() {
    let mut m = Machine::new(&["aa000036", "aa000037"]);
    let [cut, stopped] = ["aa000036", "aa000037"];
    m.look(&m.agent()).await;
    tokio::time::sleep(Duration::from_millis(5)).await;
    for j in [cut, stopped] {
        m.logged(&format!("settled {j} (killed)"));
    }
    crate::fleet::claude::jobfiles::set_stopped(&m.f.dir(0), stopped);
    m.all_run(None);
    let a = m.agent();
    m.look(&a).await;
    m.until(&a, cut, Step::Resumed).await;
    m.started(cut, 1).await;
    m.wait().await;
    assert_eq!((m.starts(stopped), m.step(stopped)), (0, None));
}

/// Its process ends before Claude Code's word of the command got to it, and that comes only once.
#[tokio::test]
async fn one_woken_that_ends_at_once_is_told_by_pooltime() {
    let job = "aa000035";
    let m = Machine::new(&[job]);
    let a = m.agent();
    a.r.reached();
    let command = waits_for_a_command(&m, &a, job).await;
    put_to_sleep(&m, job, &[&command]);
    m.look(&a).await;
    end(command);
    m.look(&a).await;
    m.until(&a, job, Step::Started).await;
    m.started(job, 1).await;
    m.took(job);
    m.at_work(job, "local_bash", Some(9));
    m.look(&a).await;
    assert!(!m.of(job).unwrap().settled);
    m.logged(&format!("settled {job} (done)"));
    m.at_work(job, "local_bash", None);
    m.look(&a).await;
    m.until(&a, job, Step::Resumed).await;
    m.started(job, 2).await;
    let said = m.queued(job);
    assert!(
        said.contains("ran on") && !said.contains("Every process"),
        "{said}"
    );
}

/// What it waited for ended with it: it is told so, and not every hour without end.
#[tokio::test]
async fn one_that_loses_what_it_waits_for_each_time_is_given_up() {
    let job = "aa000032";
    let m = Machine::new(&[job]);
    let a = m.agent();
    a.r.reached();
    for n in 1..=TRIES + 1 {
        m.took(job);
        if let Some(r) = m.of(job) {
            // It had read the message, and set up its watch again.
            m.talked(job, &[(r.tries[0] + 1, answered("I watch it again"))]);
        }
        m.at_work(job, "monitor", Some(8));
        m.look(&a).await;
        // Once it had run for long enough.
        if n > 1 {
            let mut inner = a.r.inner();
            let r = &mut inner.restart.as_mut().unwrap().sessions[0];
            r.settled = true;
        }
        m.retired(job);
        m.at_work(job, "monitor", None);
        m.look(&a).await;
        if n <= TRIES {
            m.until(&a, job, Step::Resumed).await;
            m.started(job, n).await;
            assert!(m.queued(job).contains("still running"));
            assert_eq!(m.of(job).unwrap().rounds, n);
        }
    }
    assert_eq!(m.step(job), Some((Step::GaveUp, Some(Reason::Ended))));
    m.wait().await;
    assert_eq!(m.starts(job), TRIES);
    // Its user writes to it, and it begins anew.
    m.took(job);
    m.talked(job, &[(now_ms() + 1, asked("go on"))]);
    m.at_work(job, "monitor", Some(9));
    m.look(&a).await;
    m.retired(job);
    m.at_work(job, "monitor", None);
    m.look(&a).await;
    m.until(&a, job, Step::Resumed).await;
    assert_eq!(m.of(job).unwrap().rounds, 1);
}

#[tokio::test]
async fn one_started_right_before_the_next_power_cut_is_not_lost() {
    let mut m = Machine::new(&["aa000013"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000013", Step::Resumed).await;
    m.started("aa000013", 1).await;
    drop(r);
    // No look had seen it, and what runs was written long after its start.
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    v["sessions"] = json!({});
    v["at"] = json!(now_ms() + 20_000);
    std::fs::write(&file, v.to_string()).unwrap();
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000013", Step::Resumed).await;
    m.started("aa000013", 2).await;
    assert_eq!(m.of("aa000013").unwrap().tries.len(), 2);
}

/// `job`, which was at `what`, once it was started again after a reboot, and a look saw its process idle.
async fn started_and_seen_idle(job: &str, what: What, step: Step) -> Machine {
    let mut m = Machine::new(&[job]);
    m.look(&m.agent()).await;
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    v["sessions"][sid(job)]["what"] = json!(what);
    std::fs::write(&file, v.to_string()).unwrap();
    let old = now_ms() - 3_600_000;
    m.talked(job, &[(old, asked("go")), (old, answered("ok"))]);
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    m.until(&a, job, step).await;
    m.started(job, 1).await;
    let mut row = json!({"id": job, "sessionId": sid(job), "name": job, "kind": "background",
        "cwd": m.f.root(), "pid": 8, "status": "idle"});
    row["state"] = json!("working");
    std::fs::write(m.f.dir(0).join("agents.json"), json!([row]).to_string()).unwrap();
    let file = m.job_dir(job).join("state.json");
    let mut v: Value = read(&file).unwrap();
    (v["state"], v["tempo"]) = (json!("working"), json!("idle"));
    std::fs::write(&file, v.to_string()).unwrap();
    m.look(&a).await;
    assert!(m.of(job).unwrap().seen);
    let v: Value = read(&m.dir().join(RUNNING)).unwrap();
    assert_eq!(v["sessions"][sid(job)]["what"], "idle");
    m
}

/// Its process is there before it has read its message, and looks idle until then.
#[tokio::test]
async fn one_that_had_not_read_its_message_at_the_next_power_cut_goes_on() {
    let job = "aa000027";
    // The message still waits in its file; or it was read from there, and is nowhere yet, or only in
    // what the conversation notes of its queue.
    for (queued, noted) in [(true, false), (false, false), (false, true)] {
        let mut m = started_and_seen_idle(job, What::Turn, Step::Resumed).await;
        let r = m.of(job).unwrap();
        let first = note::first_line("mini-1", r.down, r.up, true);
        assert!(m.queued(job).contains(&first));
        let old = r.down - 60_000;
        let mut rows = vec![(old, asked("go")), (old, answered("ok"))];
        if noted {
            let row = json!({"type": "queue-operation", "operation": "enqueue", "content": first});
            rows.push((now_ms(), row));
        }
        if !queued {
            m.talked(job, &rows);
        }
        m.reboot();
        let a = m.agent();
        m.look(&a).await;
        let now = m.of(job).unwrap();
        assert_eq!((now.step, now.was.what), (Step::Waiting, What::Turn));
        // What fell due in the first power cut is in the message that waits, or has to be said again.
        assert_eq!(now.down == r.down, !queued);
        m.until(&a, job, Step::Resumed).await;
        m.started(job, 2).await;
        assert_eq!(m.of(job).unwrap().tries.len(), 2);
    }
}

/// One that has read it is at what it is at by now.
#[tokio::test]
async fn one_that_was_done_with_its_message_at_the_next_power_cut_is_left() {
    let job = "aa000028";
    // Read as a message of its own, or in the middle of a turn.
    for (own, done, want) in [
        (true, true, What::Idle),
        (true, false, What::Turn),
        (false, false, What::Turn),
    ] {
        let mut m = started_and_seen_idle(job, What::Question, Step::Resumed).await;
        let r = m.of(job).unwrap();
        let first = note::first_line("mini-1", r.down, r.up, true);
        let read = match own {
            true => asked(&first),
            false => json!({"type": "attachment",
                "attachment": {"type": "queued_command", "prompt": first}}),
        };
        let mut rows = vec![(r.down - 60_000, asked("go")), (now_ms(), read)];
        if done {
            rows.push((now_ms(), answered("ok")));
        }
        m.talked(job, &rows);
        m.reboot();
        let a = m.agent();
        m.look(&a).await;
        let r = m.of(job).unwrap();
        assert_eq!(r.was.what, want);
        assert_eq!(r.step == Step::Left, done);
    }
}

/// What Claude Code writes of a turn that was cut off, as it starts the session again (docs/spikes.md):
/// with that alone it hasn't read its message, and with the message it is in a turn (#870).
#[tokio::test]
async fn one_cut_off_in_a_turn_goes_on_after_the_next_power_cut_read_or_not() {
    let job = "aa000040";
    for read in [false, true] {
        let mut m = started_and_seen_idle(job, What::Turn, Step::Resumed).await;
        let r = m.of(job).unwrap();
        let old = r.down - 60_000;
        let call = json!({"type": "assistant", "message": {"model": "m", "content": [
            {"type": "tool_use", "id": "t1", "name": "Bash", "input": {}}]}});
        let cut_off = json!({"type": "user", "message": {"content": [{"type": "tool_result",
            "tool_use_id": "t1", "content": "[Tool call interrupted: the session ended before …]"}]}});
        let none = json!({"type": "assistant", "message": {"model": "<synthetic>",
            "content": [{"type": "text", "text": "No response requested."}]}});
        let mut rows = vec![(old, asked("go")), (old, call)];
        rows.extend([(now_ms(), cut_off), (now_ms(), none)]);
        if read {
            let first = note::first_line("mini-1", r.down, r.up, true);
            rows.push((now_ms(), asked(&first)));
        }
        m.talked(job, &rows);
        m.reboot();
        let a = m.agent();
        m.look(&a).await;
        let now = m.of(job).unwrap();
        assert_eq!((now.step, now.was.what), (Step::Waiting, What::Turn));
        assert_eq!(now.down == r.down, !read);
    }
}

/// `job` once it was resumed with a message, and its process `pid` is listed, idle; Claude Code's file
/// of it says `state`.
fn runs_as(m: &Machine, job: &str, pid: Option<u32>, state: &str) {
    m.rows_as(job, pid, "idle", "working");
    let file = m.job_dir(job).join("state.json");
    let mut v: Value = read(&file).unwrap();
    v["state"] = json!(state);
    v.as_object_mut().unwrap().remove("queuedPrompt");
    std::fs::write(file, v.to_string()).unwrap();
}

/// A session at work in the background at a power cut, or `cut_off` in a turn, started again with a
/// message. And what its later processes are given.
async fn resumed_with_a_message(
    job: &str,
    cut_off: bool,
    timing: Timing,
) -> (Machine, Agent, Taken) {
    let mut m = Machine::new(&[job]);
    let taken = m.serves();
    let old = now_ms() - 3_600_000;
    if cut_off {
        m.look(&m.agent()).await;
        m.talked(job, &[(old, asked("go"))]);
    } else {
        m.talked(job, &[(old, asked("go")), (old, answered("it runs"))]);
        m.at_work(job, "local_bash", Some(7));
        m.look(&m.agent()).await;
    }
    m.reboot();
    let a = m.agent_with(true, timing);
    m.look(&a).await;
    m.until(&a, job, Step::Resumed).await;
    m.started(job, 1).await;
    (m, a, taken)
}

/// More of what was said, after what there is.
fn talked_on(m: &Machine, job: &str, rows: &[Value]) {
    let file = m.talk_of(job);
    let before = std::fs::read_to_string(&file).unwrap();
    m.talked(
        job,
        &rows
            .iter()
            .map(|r| (now_ms(), r.clone()))
            .collect::<Vec<_>>(),
    );
    let now = std::fs::read_to_string(&file).unwrap();
    std::fs::write(file, before + &now).unwrap();
}

/// How pooltime's message to `job` begins.
fn message(m: &Machine, job: &str) -> String {
    let r = m.of(job).unwrap();
    note::first_line("mini-1", r.down, r.up, true)
}

/// The process of `job` ended before it had read what it was given, and it has another one, `pid`.
async fn loses_it(m: &Machine, a: &Agent, job: &str, pid: u32) {
    runs_as(m, job, Some(pid - 1), "running");
    m.look(a).await;
    runs_as(m, job, Some(pid), "running");
    m.look(a).await;
}

/// `job` was given its message for the `n`th time.
async fn given(m: &Machine, job: &str, n: usize) {
    for _ in 0..3000 {
        let r = m.of(job).unwrap();
        if r.tries.len() == n && r.step == Step::Resumed {
            return;
        }
        tokio::time::sleep(Duration::from_millis(10)).await;
    }
    panic!("{:?}", m.of(job));
}

/// Its process ended before it had read its message, and Claude Code started another without it, as it
/// does after 10 s: it is told again, once (#860).
#[tokio::test]
async fn one_whose_message_went_with_its_process_is_told_again() {
    let job = "aa000041";
    // The agent saw the one process and the other; or Claude Code's file between them.
    for seen in [true, false] {
        let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
        // It may have been noted in that process's queue.
        let first = message(&m, job);
        let noted = json!({"type": "queue-operation", "operation": "enqueue", "content": first});
        talked_on(&m, job, &[noted]);
        match seen {
            true => runs_as(&m, job, Some(8), "running"),
            false => runs_as(&m, job, Some(8), "crashed"),
        }
        m.look(&a).await;
        m.wait().await;
        assert_eq!(m.of(job).unwrap().tries.len(), 1, "it may still read it");
        runs_as(&m, job, Some(9), "running");
        m.look(&a).await;
        given(&m, job, 2).await;
        let all = taken.lock().unwrap().clone();
        assert_eq!(all.len(), 1);
        assert!(all[0].starts_with(&first), "{all:?}");
        assert!(!all[0].contains("told so once already"), "{all:?}");
        // In the process it has now, it reads it: nothing more goes.
        talked_on(&m, job, &[asked(&first)]);
        runs_as(&m, job, Some(9), "working");
        m.look(&a).await;
        m.wait().await;
        assert_eq!(m.of(job).unwrap().tries.len(), 2);
        assert_eq!((taken.lock().unwrap().len(), m.starts(job)), (1, 1));
    }
}

/// Nothing goes twice: one that had read it, one whose process is the same, one that its user stopped.
#[tokio::test]
async fn one_that_may_have_its_message_is_not_told_again() {
    let job = "aa000042";
    for case in ["read", "same", "stopped"] {
        let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
        runs_as(&m, job, Some(8), "running");
        m.look(&a).await;
        match case {
            "read" => {
                talked_on(&m, job, &[asked(&message(&m, job))]);
                runs_as(&m, job, Some(9), "running");
            }
            "same" => runs_as(&m, job, Some(8), "running"),
            _ => {
                runs_as(&m, job, None, "stopped");
                m.rows_as(job, None, "", "stopped");
            }
        }
        m.look(&a).await;
        m.wait().await;
        assert_eq!(m.of(job).unwrap().tries.len(), 1, "{case}");
        assert_eq!(
            (taken.lock().unwrap().len(), m.starts(job)),
            (0, 1),
            "{case}"
        );
    }
}

/// Its user stops it while the message waits for its turn to be sent again: it stays stopped.
#[tokio::test]
async fn one_stopped_before_it_is_told_again_is_not_started() {
    let job = "aa000043";
    let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
    // As `stop_session` does: the lock, its own note of it, then `claude stop`.
    let turn = lock::wait(&sid(job)).await.unwrap();
    loses_it(&m, &a, job, 9).await;
    m.until(&a, job, Step::Sending).await;
    jobfiles::set_stopped(&m.f.dir(0), job);
    runs_as(&m, job, None, "stopped");
    m.rows_as(job, None, "", "stopped");
    drop(turn);
    assert_eq!(m.until(&a, job, Step::Left).await, Some(Reason::Stopped));
    assert_eq!((taken.lock().unwrap().len(), m.starts(job)), (0, 1));
}

/// Claude Code itself tells one that was cut off in a turn to go on, and a slow machine takes a while to
/// get there: nothing else goes before that. Nor is it waited for without end.
#[tokio::test]
async fn one_cut_off_in_a_turn_is_left_to_claude_code_for_a_while() {
    let job = "aa000044";
    let slow = Timing {
        ended: Duration::from_secs(3600),
        ..QUICK
    };
    let (m, a, taken) = resumed_with_a_message(job, true, slow).await;
    loses_it(&m, &a, job, 9).await;
    for _ in 0..3 {
        m.look(&a).await;
        m.wait().await;
    }
    assert_eq!(m.of(job).unwrap().tries.len(), 1);
    let by_itself = asked(&format!("Go on. Note: {RESTARTED}"));
    talked_on(&m, job, &[by_itself, answered("done")]);
    m.look(&a).await;
    m.wait().await;
    let r = m.of(job).unwrap();
    assert_eq!((r.step, r.tries.len()), (Step::Resumed, 1));
    assert!(taken.lock().unwrap().is_empty());

    let (m, a, taken) = resumed_with_a_message(job, true, QUICK).await;
    loses_it(&m, &a, job, 9).await;
    given(&m, job, 2).await;
    assert_eq!(taken.lock().unwrap().len(), 1);
}

/// The first try's message was read, the second's went with its process. What the first had said is no
/// reason to take the second for read, again at each look.
#[tokio::test]
async fn one_that_loses_a_later_message_is_told_again_too() {
    let job = "aa000045";
    let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
    let first = message(&m, job);
    talked_on(&m, job, &[asked(&first)]);
    runs_as(&m, job, Some(8), "working");
    let file = m.job_dir(job).join("state.json");
    let mut v: Value = read(&file).unwrap();
    v["tempo"] = json!("active");
    std::fs::write(&file, v.to_string()).unwrap();
    m.look(&a).await;
    // It ends in that turn, and stays away.
    m.rows_as(job, None, "", "working");
    m.look(&a).await;
    given(&m, job, 2).await;
    m.started(job, 2).await;
    loses_it(&m, &a, job, 11).await;
    given(&m, job, 3).await;
    let all = taken.lock().unwrap().clone();
    assert_eq!(all.len(), 1);
    assert!(all[0].contains("told so once already"), "{all:?}");

    // Lost for the third time: that is said, also while the process sits there, until it goes on.
    loses_it(&m, &a, job, 13).await;
    for _ in 0..3 {
        m.look(&a).await;
        assert_eq!(m.step(job), Some((Step::GaveUp, Some(Reason::Ended))));
    }
    talked_on(&m, job, &[asked("and?"), answered("on it")]);
    m.look(&a).await;
    assert_eq!(m.step(job).unwrap().0, Step::Resumed);
    assert_eq!((taken.lock().unwrap().len(), m.starts(job)), (1, 2));
}

/// It may have arrived when the service gives no answer, or the agent ends in that moment: it is looked for
/// before it goes again, though the session had been given it before.
#[tokio::test]
async fn one_that_may_have_got_it_the_second_time_is_not_told_again() {
    let job = "aa000046";
    for agent_ends in [false, true] {
        let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
        let (sock, talk) = (m.f.root().join("s"), m.talk_of(job));
        let rows = [asked(&message(&m, job)), answered("on it")];
        let read_it = move || {
            use std::io::Write;
            let at = time::OffsetDateTime::now_utc();
            let at = at.format(&time::format_description::well_known::Rfc3339);
            let mut f = std::fs::OpenOptions::new()
                .append(true)
                .open(&talk)
                .unwrap();
            for mut v in rows.clone() {
                v["timestamp"] = json!(at.as_ref().unwrap());
                writeln!(f, "{v}").unwrap();
            }
        };
        let given_it = match agent_ends {
            true => {
                loses_it(&m, &a, job, 9).await;
                given(&m, job, 2).await;
                let at = m.of(job).unwrap().tries[1];
                drop(a);
                read_it();
                // As it was kept right before the message went.
                m.edit(job, |r| (r.step, r.unsure) = (Step::Sending, Some(at)));
                let a = m.agent();
                m.look(&a).await;
                a.r.reached();
                m.until(&a, job, Step::Resumed).await;
                m.wait().await;
                taken
            }
            false => {
                std::fs::remove_file(&sock).unwrap();
                let listener = tokio::net::UnixListener::bind(&sock).unwrap();
                let log = taken.clone();
                // It gives the session each message and hangs up.
                tokio::spawn(async move {
                    use tokio::io::{AsyncBufReadExt, BufReader};
                    while let Ok((s, _)) = listener.accept().await {
                        let mut line = String::new();
                        let _ = BufReader::new(s).read_line(&mut line).await;
                        if line.contains("\"reply\"") {
                            read_it();
                            log.lock().unwrap().push(line);
                        }
                    }
                });
                loses_it(&m, &a, job, 9).await;
                given(&m, job, 2).await;
                m.wait().await;
                taken
            }
        };
        let r = m.of(job).unwrap();
        assert_eq!((r.step, r.tries.len()), (Step::Resumed, 2), "{r:?}");
        assert_eq!(given_it.lock().unwrap().len(), 1, "{agent_ends}");
    }
}

/// The agent ended as the message went, and the next one is there before the slow process has written it
/// down: it waits for that, but not for ever.
#[tokio::test]
async fn one_whose_process_is_still_coming_up_is_not_told_again() {
    let job = "aa000049";
    let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
    drop(a);
    let first = message(&m, job);
    let as_it_was = |r: &mut Resume| {
        (r.step, r.heard, r.armed) = (Step::Sending, false, None);
        (r.unsure, r.why, r.later) = (Some(r.tries[0]), None, None);
    };
    let slow = Timing {
        ended: Duration::from_secs(3600),
        ..QUICK
    };
    // Its process is listed, or not even that.
    for pid in [Some(8), None] {
        runs_as(&m, job, pid, "working");
        m.edit(job, as_it_was);
        let a = m.agent_with(true, slow);
        m.look(&a).await;
        a.r.reached();
        for _ in 0..3000 {
            if m.of(job).unwrap().why == Some(Reason::Later) {
                break;
            }
            tokio::time::sleep(Duration::from_millis(10)).await;
        }
        m.wait().await;
        let r = m.of(job).unwrap();
        assert_eq!((r.why, r.tries.len()), (Some(Reason::Later), 1), "{r:?}");
        assert_eq!(
            (taken.lock().unwrap().len(), m.starts(job)),
            (0, 1),
            "{pid:?}"
        );
    }
    // It has read it: that is all.
    runs_as(&m, job, Some(8), "working");
    let (at, before) = (
        m.talk_of(job),
        std::fs::read_to_string(m.talk_of(job)).unwrap(),
    );
    talked_on(&m, job, &[asked(&first)]);
    m.edit(job, as_it_was);
    let a = m.agent_with(true, slow);
    m.look(&a).await;
    a.r.reached();
    m.until(&a, job, Step::Resumed).await;
    assert_eq!((taken.lock().unwrap().len(), m.starts(job)), (0, 1));
    drop(a);
    // It never does, and the time is over.
    std::fs::write(at, before).unwrap();
    m.edit(job, as_it_was);
    let a = m.agent();
    m.look(&a).await;
    a.r.reached();
    given(&m, job, 2).await;
    assert_eq!(taken.lock().unwrap().len(), 1);
}

/// What it is given goes nowhere: after the last try it is given up, and not taken for one that goes on
/// because its process sits there. Once the service is well again, it gets it.
#[tokio::test]
async fn one_that_cannot_be_told_again_is_given_up() {
    let job = "aa000047";
    let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
    std::fs::rename(m.f.root().join("s"), m.f.root().join("off")).unwrap();
    loses_it(&m, &a, job, 9).await;
    m.until(&a, job, Step::GaveUp).await;
    for _ in 0..3 {
        m.look(&a).await;
        assert_eq!(m.step(job), Some((Step::GaveUp, Some(Reason::NotStarted))));
    }
    assert_eq!((taken.lock().unwrap().len(), m.starts(job)), (0, 1));

    let patient = Timing {
        again: Duration::from_secs(3600),
        ..QUICK
    };
    // Gone for one try; or a permission prompt can't be ruled out, as a file can't be read just then.
    for doubt in [false, true] {
        let (m, a, taken) = resumed_with_a_message(job, false, patient).await;
        let (sock, off) = (m.f.root().join("s"), m.f.root().join("off"));
        let odd = format!("sessions/{}.json", std::process::id());
        let odd = m.f.dir(0).join(odd);
        match doubt {
            true => {
                std::fs::create_dir_all(odd.parent().unwrap()).unwrap();
                std::fs::write(&odd, "{").unwrap();
            }
            false => std::fs::rename(&sock, &off).unwrap(),
        }
        loses_it(&m, &a, job, 9).await;
        for _ in 0..3000 {
            if m.of(job).unwrap().detail.is_some() {
                break;
            }
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
        let r = m.of(job).unwrap();
        assert_eq!((r.step, r.tries.len()), (Step::Waiting, 2), "{r:?}");
        match doubt {
            true => std::fs::remove_file(odd).unwrap(),
            false => std::fs::rename(&off, &sock).unwrap(),
        }
        // The hour is over.
        drop(a);
        m.edit(job, |r| r.later = None);
        let a = m.agent();
        m.look(&a).await;
        a.r.reached();
        given(&m, job, 3).await;
        let all = taken.lock().unwrap().clone();
        assert_eq!(all.len(), 1, "{doubt}");
        assert!(!all[0].contains("told so once already"), "{all:?}");
    }
}

/// While its new process is busy it may be at a turn, and isn't told; but not for ever, as a command in the
/// background keeps it busy, too.
#[tokio::test]
async fn one_that_lost_its_message_and_is_busy_is_told_in_the_end() {
    let job = "aa000048";
    let (m, a, taken) = resumed_with_a_message(job, false, QUICK).await;
    runs_as(&m, job, Some(8), "running");
    m.look(&a).await;
    m.rows_as(job, Some(9), "busy", "working");
    m.look(&a).await;
    m.wait().await;
    let r = m.of(job).unwrap();
    assert_eq!((r.step, r.tries.len()), (Step::Waiting, 1), "{r:?}");
    assert!(taken.lock().unwrap().is_empty());
    // For an agent to which that was long ago.
    drop(a);
    let long_ago = Timing {
        settle: Duration::ZERO,
        ..QUICK
    };
    let a = m.agent_with(true, long_ago);
    m.look(&a).await;
    a.r.reached();
    given(&m, job, 2).await;
    assert_eq!(taken.lock().unwrap().len(), 1);
}

/// Its user had answered it before pooltime's message went, which then only waited behind that turn.
#[tokio::test]
async fn an_answer_before_an_unread_message_counts_after_the_next_power_cut() {
    let job = "aa00002a";
    let mut m = started_and_seen_idle(job, What::Question, Step::Resumed).await;
    let up = now_ms() / 1000 * 1000 - 10 * 60_000;
    m.edit(job, |r| (r.up, r.down) = (up, up - 60_000));
    let first = note::first_line("mini-1", up - 60_000, up, true);
    let noted = json!({"type": "queue-operation", "operation": "enqueue", "content": first});
    m.talked(
        job,
        &[
            (up - 120_000, asked("go")),
            (up + 60_000, asked("Blue, go ahead")),
            (now_ms(), noted),
        ],
    );
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    assert_eq!(m.of(job).unwrap().was.what, What::Turn);
}

/// Its schedules are armed a moment after its process is there.
#[tokio::test]
async fn one_started_for_its_schedules_is_started_again_after_the_next_power_cut() {
    let job = "aa000029";
    let mut m = started_and_seen_idle(job, What::Schedule, Step::Started).await;
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    m.until(&a, job, Step::Started).await;
    m.started(job, 2).await;
}

#[tokio::test]
async fn without_a_reboot_only_what_was_cut_off_goes_on() {
    let jobs = ["aa000014", "aa000015", "aa000016"];
    let [cut, ended, asked] = jobs;
    let mut m = Machine::new(&jobs);
    m.look(&m.agent()).await;
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    v["sessions"][sid(ended)]["gone"] = json!(now_ms());
    v["sessions"][sid(asked)]["what"] = json!("asked");
    std::fs::write(&file, v.to_string()).unwrap();
    m.all_run(None);
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, cut, Step::Resumed).await;
    m.started(cut, 1).await;
    m.wait().await;
    let said = m.queued(cut);
    assert!(
        said.contains("The machine stayed up") && !said.contains("went down"),
        "{said}"
    );
    assert_eq!((m.starts(ended), m.starts(asked)), (0, 0));
    assert_eq!((m.step(ended), m.step(asked)), (None, None));
}

#[tokio::test]
async fn what_did_not_go_on_is_said_until_it_does_or_is_removed() {
    let jobs = ["aa000017", "aa000018"];
    let [damaged, homeless] = jobs;
    let mut m = Machine::new(&jobs);
    m.look(&m.agent()).await;
    std::fs::write(m.job_dir(damaged).join("state.json"), "").unwrap();
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    v["sessions"][sid(homeless)]["cwd"] = json!(m.f.root().join("gone"));
    std::fs::write(&file, v.to_string()).unwrap();
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    assert_eq!(
        m.until(&r, damaged, Step::Left).await,
        Some(Reason::Damaged)
    );
    assert_eq!(
        m.until(&r, homeless, Step::Left).await,
        Some(Reason::FolderGone)
    );
    // Under the name it has now.
    let renamed = SessionInfo {
        session_id: sid(homeless),
        name: "new name".into(),
        ..Default::default()
    };
    let said = r.r.result(&[renamed]).unwrap();
    assert_eq!((said.resumed, said.to_come, said.failed.len()), (0, 0, 2));
    let of = |job: &str| said.failed.iter().find(|f| f.session_id == sid(job));
    let gone = of(homeless).unwrap();
    assert_eq!(
        (&*gone.name, &*gone.was, &*gone.why, gone.next.as_deref()),
        (
            "new name",
            "in a turn",
            "its folder is gone",
            Some("remove it")
        )
    );
    assert_eq!(of(damaged).unwrap().next, None);
    m.rows.retain(|(j, _)| j != homeless);
    m.all_run(Some(8));
    m.look(&r).await;
    assert_eq!(m.step(damaged), Some((Step::Resumed, None)));
    assert_eq!(m.step(homeless), None);
    let said = r.r.result(&[]).unwrap();
    assert_eq!((said.resumed, said.failed.len()), (1, 0));
}

/// Its worktree went while it slept or the machine was down: it goes on in its project's folder.
#[tokio::test]
async fn one_whose_worktree_is_gone_goes_on_in_its_project() {
    let jobs = ["aa000117", "aa000118", "aa000119", "aa000120"];
    let [cut, scheduled, moved_in, at_home] = jobs;
    let mut m = Machine::new(&jobs);
    m.look(&m.agent()).await;
    let app = m.f.root().join("app");
    std::fs::create_dir_all(&app).unwrap();
    let gone = app.join(".claude/worktrees/gone");
    m.job(cut, json!({"state": "working", "cwd": gone}));
    let old = now_ms() - 3_600_000;
    m.talked(scheduled, &[(old, asked("go")), (old, answered("ok"))]);
    let talk = m.talk_of(scheduled);
    m.job(
        scheduled,
        json!({"state": "failed", "cwd": gone, "linkScanPath": talk}),
    );
    // It made itself the worktree: Claude Code records the folder it was started in.
    m.job(moved_in, json!({"state": "working", "cwd": app}));
    // Only a folder in its worktree went: its work is still there, and it stays with it.
    let tree = app.join(".claude/worktrees/feat");
    std::fs::create_dir_all(&tree).unwrap();
    m.job(
        at_home,
        json!({"state": "working", "cwd": tree.join("web")}),
    );
    let file = m.dir().join(RUNNING);
    let mut v: Value = read(&file).unwrap();
    for job in jobs {
        v["sessions"][sid(job)]["cwd"] = json!(gone);
    }
    v["sessions"][sid(at_home)]["cwd"] = json!(tree.join("web"));
    v["sessions"][sid(scheduled)]["what"] = json!("schedule");
    std::fs::write(&file, v.to_string()).unwrap();
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, cut, Step::Resumed).await;
    m.until(&r, moved_in, Step::Resumed).await;
    m.until(&r, at_home, Step::Resumed).await;
    m.until(&r, scheduled, Step::Started).await;
    for job in jobs {
        m.started(job, 1).await;
        let now: Value = read(&m.job_dir(job).join("state.json")).unwrap();
        let at = if job == at_home { &tree } else { &app };
        assert_eq!(now["cwd"], json!(at), "{job}");
    }
    let told = format!(
        "Your folder is gone, so you are in `{}` now.",
        app.display()
    );
    for job in [cut, moved_in] {
        assert!(m.queued(job).contains(&told), "{}", m.queued(job));
    }
    assert_eq!(m.queued(scheduled), "");
    let kept = m.queued(at_home);
    assert!(
        !kept.is_empty() && !kept.contains("worktree of your own"),
        "{kept}"
    );
}

#[tokio::test]
async fn a_board_alone_keeps_no_session_down() {
    let mut m = Machine::new(&["aa000019"]);
    std::fs::create_dir_all(m.job_dir("aa000019").join("tmp")).unwrap();
    std::fs::write(
        m.job_dir("aa000019").join("tmp/board.json"),
        r#"{"v": 1, "questions": []}"#,
    )
    .unwrap();
    m.look(&m.agent()).await;
    m.reboot();
    crate::config::set_thread_home(Some(m.f.root().to_owned()));
    let r = m.agent();
    crate::config::set_thread_home(None);
    m.look(&r).await;
    m.until(&r, "aa000019", Step::Resumed).await;
}

fn asked(text: &str) -> Value {
    json!({"type": "user", "message": {"role": "user", "content": text}})
}

fn answered(text: &str) -> Value {
    json!({"type": "assistant", "message": {"role": "assistant", "model": "m",
        "content": [{"type": "text", "text": text}]}})
}

/// `job` as it waits after a reboot that ended ten minutes ago, half an hour after it began.
async fn waiting(m: &mut Machine, job: &str) -> (Agent, Resume, u64) {
    m.look(&m.agent()).await;
    m.reboot();
    let a = m.agent();
    m.look(&a).await;
    let mut r = m.of(job).unwrap();
    assert_eq!(r.step, Step::Waiting);
    let up = now_ms() / 1000 * 1000 - 10 * 60_000;
    (r.up, r.down) = (up, up - 30 * 60_000);
    (a, r, up)
}

#[tokio::test]
async fn what_happened_since_is_looked_at_right_before() {
    let mut m = Machine::new(&["aa000020"]);
    let (a, mut r, up) = waiting(&mut m, "aa000020").await;
    r.was.what = What::Question;
    let before = (r.down - 5_000, asked("go"));
    m.talked("aa000020", std::slice::from_ref(&before));
    let seen = m.seen(&a, &r).await;
    assert!(seen.text.contains("they have not"), "{}", seen.text);
    assert!(!seen.ended && !seen.told);

    // Its user has answered, and it is on that.
    let theirs = (up + 60_000, asked("Blue, go ahead"));
    m.talked("aa000020", &[before.clone(), theirs.clone()]);
    let seen = m.seen(&a, &r).await;
    assert!(!seen.text.contains("they have not"), "{}", seen.text);
    assert!(seen.text.contains("go by it") && !seen.ended);

    // And is done with it.
    m.talked(
        "aa000020",
        &[before.clone(), theirs, (up + 90_000, answered("done"))],
    );
    assert!(m.seen(&a, &r).await.ended);

    // Claude Code's own word of a lost command is nobody's.
    let lost = asked("<task-notification>gone</task-notification>");
    m.talked("aa000020", &[before.clone(), (up + 60_000, lost)]);
    let seen = m.seen(&a, &r).await;
    assert!(seen.text.contains("they have not"), "{}", seen.text);

    // Nor is an older message of pooltime's that never went out.
    m.talked("aa000020", std::slice::from_ref(&before));
    m.job(
        "aa000020",
        json!({"state": "failed", "queuedPrompt": "[pooltime] mini-1 went down at noon"}),
    );
    let seen = m.seen(&a, &r).await;
    assert!(seen.text.contains("they have not"), "{}", seen.text);

    // A message that waits for its next start is not sent again, whatever was thought of it.
    m.talked("aa000020", &[before]);
    let first = note::first_line("mini-1", r.down, r.up, true);
    m.job(
        "aa000020",
        json!({"state": "failed", "queuedPrompt": first}),
    );
    r.heard = true;
    assert!(m.seen(&a, &r).await.told);
}

#[tokio::test]
async fn an_answer_between_two_power_cuts_counts() {
    for (then, want) in [(None, What::Turn), (Some(answered("done")), What::Finished)] {
        let mut m = Machine::new(&["aa000026"]);
        let (a, r, up) = waiting(&mut m, "aa000026").await;
        drop(a);
        m.edit("aa000026", |o| {
            (o.up, o.down) = (r.up, r.down);
            o.was.what = What::Question;
        });
        let mut rows = vec![
            (r.down - 5_000, asked("go")),
            (up + 60_000, asked("Blue, go ahead")),
        ];
        rows.extend(then.map(|t| (up + 90_000, t)));
        m.talked("aa000026", &rows);
        m.reboot();
        let a = m.agent();
        m.look(&a).await;
        assert_eq!(m.of("aa000026").unwrap().was.what, want);
    }
}

#[tokio::test]
async fn a_schedule_that_ran_is_not_missed() {
    let mut m = Machine::new(&["aa000021"]);
    let (a, mut r, _) = waiting(&mut m, "aa000021").await;
    r.was.what = What::Schedule;
    let made = json!({"type": "user", "message": {"role": "user", "content": [
            {"type": "tool_result", "tool_use_id": "t1", "content": "ok"}]},
        "toolUseResult": {"id": "c1", "recurring": true, "durable": false}});
    let call = json!({"type": "assistant", "message": {"role": "assistant", "model": "m", "content": [
        {"type": "tool_use", "id": "t1", "name": "CronCreate",
         "input": {"cron": "*/10 * * * *", "prompt": "deploy it", "recurring": true}}]}});
    let old = r.down - 3_600_000;
    let rows = vec![(old, call), (old, made), (old, answered("made"))];
    m.talked("aa000021", &rows);
    let seen = m.seen(&a, &r).await;
    assert!(
        seen.missed && seen.text.contains("machine was down"),
        "{}",
        seen.text
    );
    // One that did other work since is started for it all the same.
    let mut worked = rows.clone();
    worked.push((r.up + 60_000, answered("done")));
    m.talked("aa000021", &worked);
    r.was.what = What::Turn;
    let seen = m.seen(&a, &r).await;
    assert!(seen.ended && seen.to_come);
    r.was.what = What::Schedule;
    m.talked("aa000021", &rows);
    // Started for it, and it ran until just now.
    r.armed = Some(now_ms());
    assert!(!m.seen(&a, &r).await.missed);
    // Only the agent was away: the session ran on until the last thing it said.
    (r.armed, r.rebooted) = (None, false);
    let seen = m.seen(&a, &r).await;
    assert!(
        seen.missed && !seen.text.contains("machine was down"),
        "{}",
        seen.text
    );
    let mut rows = rows;
    rows.push((now_ms() - 1_000, asked("deploy it")));
    m.talked("aa000021", &rows);
    let missed = m.seen(&a, &r).await.missed;
    // Unless ten minutes were just over.
    assert!(!missed || now_ms() / 1000 % 600 < 3);
}

#[tokio::test]
async fn turned_off_and_on_again_nothing_old_is_started() {
    let mut m = Machine::new(&["aa000022", "aa000023"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000022", Step::Resumed).await;
    m.until(&r, "aa000023", Step::Resumed).await;
    m.started("aa000022", 1).await;
    m.started("aa000023", 1).await;
    drop(r);
    m.edit("aa000023", |r| r.step = Step::Waiting);
    let off = m.agent_that_is(false);
    assert_eq!(off.r.result(&[]), None);
    drop(off);
    let r = m.agent();
    m.look(&r).await;
    // "1 of 1" would not be true.
    assert_eq!(r.r.result(&[]), None);
    r.r.reached();
    m.wait().await;
    m.look(&r).await;
    m.wait().await;
    assert_eq!((m.starts("aa000022"), m.starts("aa000023")), (1, 1));
    assert_eq!(m.step("aa000023"), Some((Step::Left, Some(Reason::Off))));
}

#[tokio::test]
async fn one_given_up_stays_that_over_the_next_power_cut() {
    let mut m = Machine::new(&["aa000024"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.until(&r, "aa000024", Step::Resumed).await;
    m.started("aa000024", 1).await;
    drop(r);
    m.edit("aa000024", |r| r.end(Step::GaveUp, Reason::WentDown));
    let since = m.of("aa000024").unwrap().up;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    // It is not said for another week after each restart.
    let kept = m.of("aa000024").unwrap();
    assert_eq!(kept.up, since);
    assert!(kept.down <= kept.up);
    assert_eq!(r.r.result(&[]).unwrap().failed.len(), 1);
    r.r.reached();
    m.wait().await;
    assert_eq!(m.starts("aa000024"), 1);
    assert_eq!(
        m.step("aa000024"),
        Some((Step::GaveUp, Some(Reason::WentDown)))
    );
}

#[tokio::test]
async fn one_that_is_listed_no_more_is_not_waited_for() {
    let mut m = Machine::new(&["aa000025"]);
    m.look(&m.agent()).await;
    m.reboot();
    let r = m.agent();
    m.look(&r).await;
    m.rows.clear();
    m.list();
    m.look(&r).await;
    assert_eq!(
        m.until(&r, "aa000025", Step::Left).await,
        Some(Reason::Removed)
    );
}

#[test]
fn a_boot_has_an_id_and_a_time() {
    let (id, at) = this_boot();
    assert_eq!(this_boot().0, id);
    assert!(!id.is_empty());
    assert!(at.is_some_and(|at| at > 0 && at < now_ms()));
}

/// What the screens get: who counts as what, and until when.
#[test]
fn the_result_counts_what_had_something_to_go_on_with() {
    const HOUR: u64 = 3_600_000;
    let up = 1_000 * HOUR;
    let one = |step: Step, why: Option<Reason>| -> Resume {
        serde_json::from_value(json!({
            "session": "s", "profile": "p", "job": "j", "name": "n", "cwd": "/x", "pid": 1,
            "what": "turn", "down": up - HOUR, "up": up, "rebooted": true, "step": step, "why": why,
        }))
        .unwrap()
    };
    let of = |sessions: Vec<Resume>| Restart {
        rebooted: true,
        down: up - HOUR,
        up,
        sessions,
        ..Default::default()
    };
    let left = |why| one(Step::Left, Some(why));
    let rest = vec![
        one(Step::Resumed, None),
        one(Step::Started, None),
        left(Reason::Idle),
        left(Reason::Finished),
        left(Reason::Stopped),
        // Not here any more, or somebody else's.
        left(Reason::Removed),
        left(Reason::Kept),
    ];
    let well = of(rest.clone());
    let r = well.result(up + HOUR).unwrap();
    assert_eq!((r.at, r.down_ms), (up, Some(HOUR)));
    assert_eq!((r.resumed, r.to_come, r.others), (2, 0, 3));
    assert!(r.failed.is_empty());
    assert_eq!(well.result(up + 24 * HOUR), None);

    // One that is still to come, or didn't, keeps it there; the latter for a week.
    let mut open = rest.clone();
    open.push(one(Step::Waiting, None));
    assert_eq!(of(open).result(up + 1_000 * HOUR).unwrap().to_come, 1);
    for (step, why, next) in [
        (Step::GaveUp, Reason::Ended, Some("message it to try again")),
        (Step::Left, Reason::FolderGone, Some("remove it")),
        (Step::Left, Reason::ProfileGone, None),
    ] {
        let mut all = rest.clone();
        all.push(one(step, Some(why)));
        let all = of(all);
        let r = all.result(up + 6 * 24 * HOUR).unwrap();
        assert_eq!(r.failed.len(), 1);
        assert_eq!(r.failed[0].next.as_deref(), next);
        assert_eq!(all.result(up + 7 * 24 * HOUR), None);
    }

    // No time that isn't known, and nothing to say when the machine stayed up and all went on resting.
    let unknown = Restart {
        down: 0,
        ..of(rest)
    };
    assert_eq!(unknown.result(up).unwrap().down_ms, None);
    let mut stayed = of(vec![left(Reason::Idle)]);
    assert!(stayed.result(up).is_some());
    stayed.rebooted = false;
    assert_eq!(stayed.result(up), None);

    // Cut off again in the same boot, three days later, with the machine up all the time.
    let later = up + 72 * HOUR;
    let mut again = well;
    for step in [Step::Resumed, Step::Waiting] {
        let mut r = one(step, None);
        (r.up, r.rebooted) = (later, false);
        again.sessions.push(r);
    }
    let r = again.result(later + HOUR).unwrap();
    assert_eq!((r.at, r.rebooted, r.down_ms), (later, false, None));
    assert_eq!((r.resumed, r.to_come, r.others), (1, 1, 0));

    // One that only waits for its answer, which can still be given, takes nothing from the reboot.
    let mut asks = one(Step::Left, Some(Reason::Answerable));
    (asks.up, asks.rebooted) = (up + HOUR, false);
    let r = of(vec![one(Step::Resumed, None), asks]);
    let r = r.result(up + 2 * HOUR).unwrap();
    assert_eq!((r.at, r.rebooted, r.resumed), (up, true, 1));
}
