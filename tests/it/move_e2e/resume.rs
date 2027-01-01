//! After a power cut: every process of the machine's Claude Code is killed at once, the agent starts
//! again, and each session does what it should, with real Claude Code. What it is at is made by the
//! fake model, by the word its first message starts with.

use std::time::Duration;

use pooltime::fleet::agent::resume::{Reason, Restart, Resume, Step};
use pooltime::fleet::claude::reply::REPLY_UNSURE;
use serde_json::{json, Value};

use super::gate;
use super::rig::{answer, read, tool_call, write, Machine, Rig, Setup, SESSION_WAIT};
use crate::support::fake_anthropic::Recorded;

/// What the user's messages of a request say, tool results left out.
fn said(body: &Value) -> Vec<String> {
    let messages = body["messages"].as_array().into_iter().flatten();
    let texts = messages
        .filter(|m| m["role"] == "user")
        .flat_map(|m| match &m["content"] {
            Value::String(s) => vec![s.clone()],
            Value::Array(b) => (b.iter())
                .filter_map(|b| b["text"].as_str().map(str::to_owned))
                .collect(),
            _ => Vec::new(),
        });
    texts.collect()
}

const NOTE: &str = "[pooltime] laptop went down at ";
const KINDS: [&str; 10] = [
    "TURN", "SILENT", "WORK", "ASK", "PROMPT", "CRON", "WAKE", "DONE", "STOP", "WAIT",
];
/// Claude Code takes a session that says so for `done`, whatever still runs.
const RESULT: &str = "result: The work is finished.";

/// The kind of session a request is from: the word its first message starts with.
fn kind(body: &Value) -> Option<&'static str> {
    let all = said(body).join("\n");
    KINDS
        .into_iter()
        .find(|k| all.contains(&format!("KIND-{k}")))
}

/// Whether the session has called a tool since `after` was said (or ever).
fn called(body: &Value, after: Option<&str>) -> bool {
    let all = body["messages"].as_array().cloned().unwrap_or_default();
    let from = after.and_then(|a| {
        all.iter()
            .rposition(|m| m["role"] == "user" && m["content"].to_string().contains(a))
    });
    all[from.unwrap_or(0)..]
        .iter()
        .any(|m| m["content"].to_string().contains("\"tool_use\""))
}

fn question() -> Value {
    json!({"questions": [{"question": "Which color?", "header": "Color", "multiSelect": false,
        "options": [{"label": "Red", "description": "Warm"}, {"label": "Blue", "description": "Cold"}]}]})
}

/// A rig whose sessions do as their kind says. `cron` is what `CRON` schedules.
async fn rig(cron: &str) -> Rig {
    let rig = Rig::new(Setup::default()).await;
    let file = rig.laptop.config.join("settings.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["env"]["ENABLE_TOOL_SEARCH"] = json!("false");
    v["permissions"] = json!({"defaultMode": "default", "ask": ["Bash(touch:*)"],
        "allow": ["Bash(sleep:*)", "CronCreate", "ScheduleWakeup"]});
    write(&file, &v.to_string());
    let cron = cron.to_owned();
    let n = std::sync::atomic::AtomicU64::new(0);
    rig.fake.route("/v1/messages", move |r: &Recorded, _| {
        let body = r.json();
        let stream = body["stream"].as_bool().unwrap_or(false);
        let tools = body["tools"].as_array().is_some_and(|t| !t.is_empty());
        let again = said(&body).iter().any(|t| t.contains(NOTE)).then_some(NOTE);
        let of = kind(&body);
        let (Some(kind), true, false) = (of, tools, called(&body, again)) else {
            let done = of == Some("WAIT") && tools;
            return answer(if done { RESULT } else { "ok" }, stream);
        };
        let (tool, input) = match (kind, again) {
            ("TURN", None) => ("Bash", json!({"command": "sleep 7001", "timeout": 600_000})),
            // Told to go on, the turn goes on for long: one that was over when the power went again would
            // be left alone, and rightly.
            ("SILENT", None) | ("TURN", Some(_)) => {
                return answer("late", stream).delay_headers(Duration::from_secs(600))
            }
            ("WORK", None) => (
                "Bash",
                json!({"command": "sleep 7002", "run_in_background": true}),
            ),
            ("WAIT", None) => (
                "Bash",
                json!({"command": "sleep 7003", "run_in_background": true}),
            ),
            ("ASK", _) => ("AskUserQuestion", question()),
            ("PROMPT", _) => ("Bash", json!({"command": "touch prompted"})),
            ("CRON", None) => (
                "CronCreate",
                json!({"cron": cron, "prompt": "TICK", "recurring": true}),
            ),
            ("WAKE", None) => (
                "ScheduleWakeup",
                json!({"delaySeconds": 60, "prompt": "WAKE-UP", "reason": "r", "noop": false}),
            ),
            _ => return answer("ok", stream),
        };
        let n = n.fetch_add(1, std::sync::atomic::Ordering::Relaxed);
        tool_call(&format!("toolu_{kind}{n}"), tool, &input, stream)
    });
    rig
}

/// Start a session of `kind` on the laptop, and wait until its row is in `status` and `at` its place.
async fn begin(rig: &Rig, kind: &str, status: &str) -> String {
    let dir = rig.laptop.repo();
    rig.laptop.trust(dir);
    let d = match rig
        .laptop
        .cli
        .dispatch(dir, kind, &format!("KIND-{kind} go"))
        .await
    {
        Ok(d) => d,
        Err(e) => rig.fail(&format!("claude --bg: {e:#}")).await,
    };
    let sid = d.session_id;
    rig.wait(&format!("{kind} to be {status}"), SESSION_WAIT, async |r| {
        let row = r.laptop.row(&sid).await.ok()??;
        // A session that is idle has answered, not just begun.
        let t = std::fs::read_to_string(r.laptop.transcript(&sid)?).ok()?;
        let far = match kind {
            "SILENT" => t.contains("KIND-SILENT"),
            "DONE" | "STOP" => t.contains("\"end_turn\""),
            "CRON" | "WAKE" => t.contains("\"tool_result\"") && t.contains("\"end_turn\""),
            _ => t.contains("\"tool_use\""),
        };
        (row["status"] == status && far).then_some(())
    })
    .await;
    sid
}

/// The agent's own record says what each of `sids` is at.
async fn written_down(rig: &Rig, all: &[(&String, &str)]) {
    rig.wait(
        "the agent to have written down what runs",
        SESSION_WAIT,
        async |r| {
            let text = std::fs::read_to_string(r.laptop.fleet.join("running.json")).ok()?;
            let v: Value = serde_json::from_str(&text).ok()?;
            all.iter()
                .all(|(sid, what)| v["sessions"][sid.as_str()]["what"] == *what)
                .then_some(())
        },
    )
    .await;
}

/// Its record, as one the machine wrote before it went down `mins` ago.
fn rebooted(m: &Machine, mins: u64) {
    let resumes = m.fleet.join("resumes.json");
    if resumes.exists() {
        let mut v: Value = serde_json::from_str(&read(&resumes)).unwrap();
        v["boot"] = json!("another boot");
        write(&resumes, &v.to_string());
    }
    let file = m.fleet.join("running.json");
    let mut v: Value = serde_json::from_str(&read(&file)).unwrap();
    v["boot"] = json!("another boot");
    v["at"] = json!(v["at"].as_u64().unwrap() - mins * 60_000);
    write(&file, &v.to_string());
}

fn after(m: &Machine, sid: &str) -> Option<Resume> {
    let r = Restart::load(&m.fleet)?;
    r.sessions.into_iter().find(|r| r.session == sid)
}

async fn all_through(rig: &Rig, sids: &[&String]) {
    rig.wait(
        "every session to be through",
        Duration::from_secs(180),
        async |r| {
            let through = |s: &&&String| {
                after(&r.laptop, s)
                    .is_some_and(|r| !matches!(r.step, Step::Waiting | Step::Sending))
            };
            (sids.iter().filter(through).count() == sids.len()).then_some(())
        },
    )
    .await;
}

/// How often the message is in the session's conversation, as its user's.
fn told(m: &Machine, sid: &str) -> usize {
    let text = read(&m.transcript(sid).unwrap());
    let rows = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    rows.filter(|r| r["type"] == "user" && r["message"]["content"].to_string().contains(NOTE))
        .count()
}

/// The first request with the message, of a session of `kind`.
async fn heard(rig: &Rig, of: &str) -> String {
    rig.wait(&format!("{of} to go on"), SESSION_WAIT, async |r| {
        let all = r.fake.requests_to("/v1/messages");
        all.iter().map(Recorded::json).find_map(|b| {
            let tools = b["tools"].as_array().is_some_and(|t| !t.is_empty());
            (tools && kind(&b) == Some(of))
                .then(|| said(&b).into_iter().rfind(|t| t.contains(NOTE)))?
        })
    })
    .await
}

async fn status(rig: &Rig, sid: &str) -> Value {
    rig.laptop.row(sid).await.unwrap().unwrap()["status"].clone()
}

/// The time `mins` ago, as date(1) writes it.
fn date(mins: u64, how: &[&str]) -> String {
    let mut out = std::process::Command::new("date");
    let at = std::time::SystemTime::now() - Duration::from_secs(mins * 60);
    let secs = at.duration_since(std::time::UNIX_EPOCH).unwrap().as_secs();
    match cfg!(target_os = "macos") {
        true => out.args(["-r", &secs.to_string()]),
        false => out.args(["-d", &format!("@{secs}")]),
    };
    let out = out.args(how).output().unwrap();
    String::from_utf8(out.stdout).unwrap().trim().to_owned()
}

/// The local time `mins` ago as a cron expression for every day.
fn daily(mins: u64) -> String {
    let text = date(mins, &["+%M %H"]);
    let f: Vec<u32> = text
        .split_whitespace()
        .map(|n| n.parse().unwrap())
        .collect();
    format!("{} {} * * *", f[0], f[1])
}

/// The conversation of `sid` so far, as one of `mins` ago.
fn talked_before(m: &Machine, sid: &str, mins: u64) {
    let file = m.transcript(sid).unwrap();
    let at = date(mins, &["-u", "+%Y-%m-%dT%H:%M:%S"]);
    let rows = read(&file);
    let rows = rows.lines().enumerate().map(|(n, l)| {
        let mut row: Value = serde_json::from_str(l).unwrap();
        if row["timestamp"].is_string() {
            row["timestamp"] = json!(format!("{at}.{n:03}Z"));
        }
        format!("{row}\n")
    });
    write(&file, &rows.collect::<String>());
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_after_a_power_cut_each_session_does_the_right_thing() {
    let Some(_turn) = gate().await else { return };
    // Due every day at the time it was 5 minutes ago: the machine will have been down then.
    let mut rig = rig(&daily(5)).await;
    let (turn, silent, work, ask, prompt, cron, done, stop) = tokio::join!(
        begin(&rig, "TURN", "busy"),
        begin(&rig, "SILENT", "busy"),
        begin(&rig, "WORK", "busy"),
        begin(&rig, "ASK", "waiting"),
        begin(&rig, "PROMPT", "waiting"),
        begin(&rig, "CRON", "idle"),
        begin(&rig, "DONE", "idle"),
        begin(&rig, "STOP", "idle"),
    );
    rig.laptop.cli.stop_session(&stop).await.unwrap();
    written_down(
        &rig,
        &[
            (&turn, "turn"),
            (&silent, "turn"),
            (&work, "work"),
            (&ask, "question"),
            (&prompt, "prompt"),
            (&cron, "schedule"),
            (&done, "idle"),
        ],
    )
    .await;

    rig.laptop.stop();
    rig.laptop.power_cut(false);
    rebooted(&rig.laptop, 10);
    // All was said before it went down. Else, on a machine that is up for less than 10 minutes (a
    // fresh one in CI), it would look as if said after the reboot, whose time is the real one.
    for sid in [&turn, &silent, &work, &ask, &prompt, &done, &stop] {
        talked_before(&rig.laptop, sid, 11);
    }
    talked_before(&rig.laptop, &cron, 20);
    let before = rig.asked_so_far();
    rig.laptop.start();
    let all = [&turn, &silent, &work, &ask, &prompt, &cron, &done];
    all_through(&rig, &all).await;

    let step = |sid: &str| after(&rig.laptop, sid).map(|r| (r.step, r.why));
    for sid in [&turn, &silent, &work, &ask, &prompt, &cron] {
        assert_eq!(
            step(sid),
            Some((Step::Resumed, None)),
            "{:?}",
            after(&rig.laptop, sid)
        );
    }
    assert_eq!(step(&done), Some((Step::Left, Some(Reason::Idle))));
    // It had no process, or none for long: nothing to go on with, either way.
    assert!(step(&stop).is_none_or(|(s, _)| s == Step::Left));

    assert!(heard(&rig, "TURN")
        .await
        .contains("in the middle of a turn"));
    assert!(heard(&rig, "SILENT")
        .await
        .contains("in the middle of a turn"));
    let said = heard(&rig, "WORK").await;
    assert!(said.contains("`sleep 7002`"), "{said}");
    let said = heard(&rig, "CRON").await;
    assert!(
        said.contains("Do each once now") && said.contains("TICK"),
        "{said}"
    );
    // Each asks again, for its user to answer.
    for (of, sid) in [("ASK", &ask), ("PROMPT", &prompt)] {
        heard(&rig, of).await;
        rig.wait(&format!("{of} to ask again"), SESSION_WAIT, async |r| {
            (status(r, sid).await == "waiting").then_some(())
        })
        .await;
    }
    assert!(
        !rig.laptop.repo().join("prompted").exists(),
        "the command ran unasked"
    );
    // Started once, told once, also a while later; the others not at all.
    tokio::time::sleep(Duration::from_secs(8)).await;
    for sid in [&turn, &silent, &work, &ask, &prompt, &cron] {
        assert_eq!(told(&rig.laptop, sid), 1);
        assert!(status(&rig, sid).await.is_string());
        assert_eq!(after(&rig.laptop, sid).unwrap().tries.len(), 1);
    }
    for sid in [&done, &stop] {
        assert_eq!(told(&rig.laptop, sid), 0);
        assert!(status(&rig, sid).await.is_null(), "it was started");
    }
    let asked = rig.fake.requests_to("/v1/messages");
    let woken = |b: &Value| matches!(kind(b), Some("DONE" | "STOP"));
    assert!(!asked[before..].iter().any(|r| woken(&r.json())));

    // The agent alone starts again: nothing is told a second time.
    rig.laptop.stop();
    rig.laptop.start();
    tokio::time::sleep(Duration::from_secs(12)).await;
    for sid in [&turn, &work, &ask, &cron] {
        assert_eq!(told(&rig.laptop, sid), 1);
    }
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_wake_up_comes_back_and_a_missed_one_runs_once() {
    let Some(_turn) = gate().await else { return };
    // Not due before tomorrow, or nearly.
    let mut rig = rig(&daily(30)).await;
    let (wake, cron) = tokio::join!(begin(&rig, "WAKE", "idle"), begin(&rig, "CRON", "idle"));
    written_down(&rig, &[(&wake, "schedule"), (&cron, "schedule")]).await;
    let due = {
        let text = read(&rig.laptop.transcript(&wake).unwrap());
        let mut rows = text
            .lines()
            .filter_map(|l| serde_json::from_str::<Value>(l).ok());
        rows.find_map(|r| r["toolUseResult"]["scheduledFor"].as_u64())
            .unwrap()
    };
    rig.laptop.stop();
    rig.laptop.power_cut(false);
    rebooted(&rig.laptop, 0);
    let now = || {
        std::time::SystemTime::now()
            .duration_since(std::time::UNIX_EPOCH)
            .unwrap()
            .as_millis() as u64
    };
    assert!(now() < due, "the machine was up when it was due");
    tokio::time::sleep(Duration::from_millis(due + 1_000 - now())).await;
    rig.laptop.start();
    all_through(&rig, &[&wake, &cron]).await;
    let said = heard(&rig, "WAKE").await;
    assert!(
        said.contains("the wake-up you had set yourself") && said.contains("WAKE-UP"),
        "{said}"
    );
    // Its time is still to come: it is started for that, and told nothing.
    let r = after(&rig.laptop, &cron).unwrap();
    assert_eq!((r.step, r.why), (Step::Started, None));
    // Claude Code asks the model first, and writes the message to the conversation a moment later.
    rig.wait("the message to be written down", SESSION_WAIT, async |r| {
        (told(&r.laptop, &wake) > 0).then_some(())
    })
    .await;
    assert_eq!((told(&rig.laptop, &wake), told(&rig.laptop, &cron)), (1, 0));
    rig.wait("the schedule to be armed", SESSION_WAIT, async |r| {
        let kinds = r.laptop.job(&cron)["inFlight"]["kinds"].to_string();
        kinds.contains("session_cron").then_some(())
    })
    .await;
    assert_eq!((told(&rig.laptop, &wake), told(&rig.laptop, &cron)), (1, 0));
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_a_shutdown_and_a_second_power_cut() {
    let Some(_turn) = gate().await else { return };
    let mut rig = rig("0 0 1 1 *").await;
    let (turn, ask, work, done) = tokio::join!(
        begin(&rig, "TURN", "busy"),
        begin(&rig, "ASK", "waiting"),
        begin(&rig, "WORK", "busy"),
        begin(&rig, "DONE", "idle"),
    );
    written_down(
        &rig,
        &[(&turn, "turn"), (&ask, "question"), (&work, "work")],
    )
    .await;
    // A planned one: the sessions are asked to end, which clears the open question, and the agent sees
    // them go.
    rig.laptop.power_cut(true);
    tokio::time::sleep(Duration::from_secs(3)).await;
    rig.laptop.stop();
    rebooted(&rig.laptop, 1);
    rig.laptop.start();
    // The power goes again as soon as the first of them is on.
    rig.wait("the first to go on", Duration::from_secs(60), async |r| {
        let all = Restart::load(&r.laptop.fleet)?.sessions;
        all.iter().any(|r| r.step == Step::Resumed).then_some(())
    })
    .await;
    rig.laptop.stop();
    rig.laptop.power_cut(false);
    rebooted(&rig.laptop, 0);
    // And before the agent is up, somebody's message has started one of them, which makes Claude
    // Code clear what its files say of the others.
    rig.wait("somebody's message to go", SESSION_WAIT, async |r| {
        match r.laptop.cli.reply_session(&work, "are you there?").await {
            Ok(_) => Some(()),
            // The service that it starts may drop the connection. They would send it again, too.
            Err(e) if format!("{e:#}").contains(REPLY_UNSURE) => None,
            Err(e) => r.fail(&format!("the message: {e:#}")).await,
        }
    })
    .await;
    rig.laptop.start();
    all_through(&rig, &[&turn, &ask, &work, &done]).await;
    for sid in [&turn, &ask, &work] {
        let r = after(&rig.laptop, sid).unwrap();
        if r.step != Step::Resumed {
            rig.fail(&format!("it does not go on: {r:?}")).await;
        }
    }
    assert_eq!(after(&rig.laptop, &done).unwrap().step, Step::Left);
    rig.wait("the question to be asked again", SESSION_WAIT, async |r| {
        (status(r, &ask).await == "waiting").then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(5)).await;
    // One at most for each time the machine went down.
    assert!((1..=2).contains(&told(&rig.laptop, &turn)));
    assert_eq!((told(&rig.laptop, &ask), told(&rig.laptop, &work)), (1, 1));
}

/// Claude Code starts a session whose process ended anew, but without the message it was started with
/// (#860): one whose turn was over gets that again, once. One that was cut off in a turn goes on by
/// Claude Code's own word, and is told nothing more.
#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_one_whose_process_crashes_as_it_is_resumed_goes_on_once() {
    let Some(_turn) = gate().await else { return };
    let mut rig = rig("0 0 1 1 *").await;
    let (turn, work) = tokio::join!(begin(&rig, "TURN", "busy"), begin(&rig, "WORK", "busy"));
    written_down(&rig, &[(&turn, "turn"), (&work, "work")]).await;
    rig.laptop.stop();
    rig.laptop.power_cut(false);
    // What is left of them names the processes that are gone.
    std::fs::remove_dir_all(rig.laptop.config.join("sessions")).unwrap();
    rebooted(&rig.laptop, 1);
    rig.laptop.start();
    tokio::task::block_in_place(|| {
        std::thread::scope(|s| {
            s.spawn(|| rig.laptop.crash_next(&turn));
            s.spawn(|| rig.laptop.crash_next(&work));
        })
    });
    heard(&rig, "WORK").await;
    let goes_on = "this session was automatically restarted after its process exited";
    rig.wait("both to have what they go on by", SESSION_WAIT, async |r| {
        let by_itself = read(&r.laptop.transcript(&turn)?).contains(goes_on);
        (told(&r.laptop, &work) > 0 && by_itself).then_some(())
    })
    .await;
    tokio::time::sleep(Duration::from_secs(8)).await;
    assert_eq!((told(&rig.laptop, &turn), told(&rig.laptop, &work)), (0, 1));
    for sid in [&turn, &work] {
        assert_eq!(after(&rig.laptop, sid).unwrap().step, Step::Resumed);
    }
}

/// What the service of `m` does to a session that is done and was idle for an hour: its process ends as
/// by a stop, and only the log says why.
async fn put_to_sleep(m: &Machine, sid: &str) {
    use std::io::Write;
    let job = &sid[..8];
    m.cli.stop(job).await.unwrap();
    let log = m.config.join("daemon.log");
    for _ in 0..100 {
        if read(&log).contains(&format!("bg settled {job} (")) {
            break;
        }
        tokio::time::sleep(Duration::from_millis(100)).await;
    }
    let at = date(0, &["-u", "+%Y-%m-%dT%H:%M:%S.000Z"]);
    let mut log = std::fs::OpenOptions::new().append(true).open(log).unwrap();
    writeln!(log, "[{at}] [bg] bg retire {job}: settled, idle 60m").unwrap();
    writeln!(log, "[{at}] [bg] bg settled {job} (done)").unwrap();
}

/// End what the background command of `sid` runs, so that the command is over.
fn end_command(m: &Machine, sid: &str) {
    let file = m.config.join("jobs").join(&sid[..8]).join("adopt.json");
    let v: Value = serde_json::from_str(&read(&file)).unwrap();
    let shell = v["shells"][0]["pid"].to_string();
    let out = std::process::Command::new("pkill")
        .args(["-P", &shell])
        .status();
    assert!(out.unwrap().success(), "its command ran on: {v}");
}

/// How often a session was told by Claude Code that its command is over.
fn told_of_its_end(m: &Machine, sid: &str) -> usize {
    let text = read(&m.transcript(sid).unwrap());
    let rows = text
        .lines()
        .filter_map(|l| serde_json::from_str::<Value>(l).ok());
    rows.filter(|r| r["type"] == "user")
        .filter(|r| {
            r["message"]["content"]
                .to_string()
                .contains("<task-notification>")
        })
        .count()
}

#[tokio::test(flavor = "multi_thread", worker_threads = 4)]
async fn e2e_one_put_to_sleep_goes_on_once_when_its_command_ends() {
    let Some(_turn) = gate().await else { return };
    let mut rig = rig("0 0 1 1 *").await;
    let (wait, stop, done) = tokio::join!(
        begin(&rig, "WAIT", "busy"),
        begin(&rig, "WAIT", "busy"),
        begin(&rig, "DONE", "idle"),
    );
    for sid in [&wait, &stop] {
        rig.wait("its turn to be over", SESSION_WAIT, async |r| {
            (r.laptop.job(sid)["state"] == "done").then_some(())
        })
        .await;
    }
    written_down(&rig, &[(&wait, "work"), (&stop, "work"), (&done, "idle")]).await;
    for sid in [&wait, &stop, &done] {
        put_to_sleep(&rig.laptop, sid).await;
    }
    rig.wait("the agent to see it asleep", SESSION_WAIT, async |r| {
        let v: Value = serde_json::from_str(&read(&r.laptop.fleet.join("running.json"))).ok()?;
        let asleep = |s: &String| v["sessions"][s.as_str()]["asleep"].is_u64();
        (asleep(&wait) && asleep(&stop)).then_some(())
    })
    .await;
    // Its user stops the other one while it sleeps. And an agent that starts again finds them as they are.
    rig.laptop.cli.stop_session(&stop).await.unwrap();
    rig.laptop.stop();
    rig.laptop.start();
    tokio::time::sleep(Duration::from_secs(8)).await;
    for sid in [&wait, &stop, &done] {
        assert!(status(&rig, sid).await.is_null(), "it was started");
    }

    end_command(&rig.laptop, &wait);
    end_command(&rig.laptop, &stop);
    rig.wait("it to go on", SESSION_WAIT, async |r| {
        let all = r.fake.requests_to("/v1/messages");
        let mut told = all.iter().map(Recorded::json);
        told.any(|b| kind(&b) == Some("WAIT") && b.to_string().contains("task-notification"))
            .then_some(())
    })
    .await;
    // Once, also a while later, and the others not at all.
    tokio::time::sleep(Duration::from_secs(12)).await;
    let r = after(&rig.laptop, &wait).unwrap();
    assert_eq!((r.step, r.tries.len(), r.settled), (Step::Started, 1, true));
    assert_eq!(told_of_its_end(&rig.laptop, &wait), 1);
    for sid in [&stop, &done] {
        assert!(status(&rig, sid).await.is_null(), "it was started");
        assert_eq!(told_of_its_end(&rig.laptop, sid), 0);
        assert_eq!(after(&rig.laptop, sid), None);
    }
}
