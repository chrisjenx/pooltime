//! Sessions whose process Claude Code ended while a command of theirs ran on in the background.
//!
//! Its service ends the process of a session that is `done` and did nothing for an hour, whatever that
//! still waits for (`docs/spikes.md`). The commands run on, and `adopt.json` in the job's folder names
//! them: the next start takes them over, and the session is told of each that ends, also of one that
//! ended meanwhile. Nothing starts it for that, so the agent does, once one of them is over.
//!
//! A session that was stopped looks the same in all of Claude Code's files, but not in its service's log.

use std::io::{Read, Seek, SeekFrom};
use std::path::Path;

use serde_json::Value;

use crate::fleet::claude::activity::is_wake_kind;
use crate::fleet::claude::{jobfiles, state};
use crate::fleet::peers::entry;

/// The most of the end of the service's log that is read.
const TAIL: u64 = 2 << 20;
/// `adopt.json` is written as the process ends, about when the log says so. The next start takes it away.
const ABOUT: u64 = 60_000;

/// What became of a session without a process.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Ended {
    /// Its commands all run on. When its process ended (Unix ms).
    Waits(u64),
    /// One of them is over, and the session doesn't know.
    Due(u64),
    /// Claude Code ended it, and with it something that it waited for (a `Monitor`, say), which the next
    /// start doesn't bring back.
    Lost(u64),
    /// It was stopped, or ended in another way, or that can't be told.
    Other,
}

/// What became of `job`, whose process is gone.
pub fn look(config_dir: &Path, job: &str) -> Ended {
    let Some(at) = by_itself(config_dir, job) else {
        return Ended::Other;
    };
    let ran_on = ran_on(config_dir, job, at);
    // Its file stays as it was then, until the service itself starts again.
    let kinds = state::read(config_dir, job).and_then(|j| j.in_flight);
    let kinds = kinds.map(|f| f.kinds).unwrap_or_default();
    let ends_too = |k: &String| !is_wake_kind(k) && !(ran_on && k.contains("bash"));
    match kinds.iter().any(ends_too) {
        true => Ended::Lost(at),
        // It had finished.
        false if !ran_on => Ended::Other,
        false if waits(config_dir, job, at) => Ended::Waits(at),
        false => Ended::Due(at),
    }
}

/// What became of `job`, which slept since `at` while its commands ran on. That needs no line in the log:
/// a long wait may outlast it.
pub fn asleep(config_dir: &Path, job: &str, at: u64) -> Ended {
    if stopped(config_dir, job, at) {
        return Ended::Other;
    }
    if waits(config_dir, job, at) {
        return Ended::Waits(at);
    }
    match log(config_dir).is_some_and(|l| started(&l, job, at)) {
        // While no agent was there to see it, say.
        true => look(config_dir, job),
        false => Ended::Due(at),
    }
}

/// Whether commands of `job` ran on when its process ended at `at`.
pub fn ran_on(config_dir: &Path, job: &str, at: u64) -> bool {
    !shells(config_dir, job, at).is_empty()
}

/// Whether those that ran on when the process of `job` ended at `at` all still do.
fn waits(config_dir: &Path, job: &str, at: u64) -> bool {
    let all = shells(config_dir, job, at);
    !all.is_empty() && all.iter().all(|(pid, began)| runs(*pid, began))
}

/// Whether pooltime was told to stop `job` since `since` (Unix ms). The log doesn't count here: what ends
/// in a shutdown looks stopped there, too.
pub fn stopped(config_dir: &Path, job: &str, since: u64) -> bool {
    jobfiles::stopped_at(config_dir, job).is_some_and(|at| at >= since)
}

/// Whether the log has more of `job` after `since` than the end of its process.
fn started(log: &str, job: &str, since: u64) -> bool {
    let settled = format!("bg settled {job} (");
    let mut its = log.lines().rev().filter(|l| l.contains(job));
    its.any(|l| !l.contains(&settled) && at(l).is_some_and(|at| at > since))
}

/// When Claude Code's service ended the process of `job` because it was idle (Unix ms). `None`: it
/// didn't, or the job was started or stopped since.
pub fn by_itself(config_dir: &Path, job: &str) -> Option<u64> {
    let at = retired(&log(config_dir)?, job)?;
    let stopped = jobfiles::stopped_at(config_dir, job);
    stopped.is_none_or(|s| s < at).then_some(at)
}

fn log(config_dir: &Path) -> Option<String> {
    let mut f = std::fs::File::open(config_dir.join("daemon.log")).ok()?;
    let len = f.metadata().ok()?.len();
    f.seek(SeekFrom::Start(len.saturating_sub(TAIL))).ok()?;
    let mut bytes = Vec::new();
    f.take(TAIL).read_to_end(&mut bytes).ok()?;
    Some(String::from_utf8_lossy(&bytes).into_owned())
}

/// When a line of the log was written (Unix ms).
fn at(line: &str) -> Option<u64> {
    state::parse_iso_ms(line.strip_prefix('[')?.split_once(']')?.0)
}

/// `[2026-12-31T21:05:26.755Z] [bg] bg retire <job>: settled, idle 60m`, and after it nothing of the job
/// but `bg settled <job> (done)`, by when its process has written what it leaves.
fn retired(log: &str, job: &str) -> Option<u64> {
    let (retire, settled) = (format!("bg retire {job}:"), format!("bg settled {job} ("));
    let mut over = false;
    for line in log.lines().rev().filter(|l| l.contains(job)) {
        if line.contains(&retire) {
            return at(line).filter(|_| over);
        }
        over = true;
        if !line.contains(&settled) || line.contains("(killed)") {
            return None;
        }
    }
    None
}

/// The commands that the process of `job`, which ended at `at`, left running: each one's process, and
/// when that began.
fn shells(config_dir: &Path, job: &str, at: u64) -> Vec<(u32, String)> {
    let read = || -> Option<Value> {
        let file = jobfiles::job_path(config_dir, job)?.join("adopt.json");
        serde_json::from_slice(&std::fs::read(file).ok()?).ok()
    };
    let v = read().unwrap_or_default();
    let written = v.get("writtenAtMs").and_then(Value::as_u64);
    if written.is_none_or(|w| w.abs_diff(at) > ABOUT) {
        return Vec::new();
    }
    let all = v.get("shells").and_then(Value::as_array);
    let one = |s: &Value| {
        let pid = s.get("pid")?.as_u64()?.try_into().ok()?;
        Some((pid, s.get("procStart")?.as_str()?.to_owned()))
    };
    all.into_iter().flatten().filter_map(one).collect()
}

/// Whether process `pid` is still the one that began at `began`. Where that can't be told it is.
fn runs(pid: u32, began: &str) -> bool {
    // Claude Code has it in clock ticks on Linux, and as `ps` says it on macOS.
    let now = match began.bytes().all(|b| b.is_ascii_digit()) {
        true => ticks(pid),
        false => entry::proc_start(pid).ok(),
    };
    entry::pid_alive(pid) && now.is_none_or(|now| now == began)
}

/// When process `pid` began, in ticks since the boot (Linux).
fn ticks(pid: u32) -> Option<String> {
    let stat = std::fs::read_to_string(format!("/proc/{pid}/stat")).ok()?;
    // After the name, which may hold anything, from the state on (field 3): field 22.
    let after = stat.rsplit_once(')')?.1;
    after.split_whitespace().nth(19).map(str::to_owned)
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const JOB: &str = "aa0000f0";
    const AT: &str = "2026-12-31T21:05:26.755Z";

    fn line(what: &str) -> String {
        format!("[{AT}] [bg] bg {what}\n")
    }

    #[test]
    fn only_what_claude_code_ended_itself_counts() {
        let retire = line(&format!("retire {JOB}: settled, idle 60m"));
        let done = line(&format!("settled {JOB} (done)"));
        let killed = line(&format!("settled {JOB} (killed)"));
        let started = line(&format!("claimed-spare {JOB} (fleet)"));
        let other = line("settled bb0000f0 (killed)");
        let at = state::parse_iso_ms(AT);
        for (log, want) in [
            (vec![&started, &retire, &done, &other], at),
            // Its process is on its way out.
            (vec![&started, &retire], None),
            // Stopped, crashed, started again, or not known.
            (vec![&started, &killed], None),
            (vec![&started, &done], None),
            (vec![&retire, &done, &started], None),
            (vec![&retire, &done, &started, &killed], None),
            (vec![&other], None),
        ] {
            let text: String = log.into_iter().map(String::as_str).collect();
            assert_eq!(retired(&text, JOB), want, "{text}");
        }
    }

    #[test]
    fn its_commands_say_when_it_is_due() {
        let dir = tempfile::tempdir().unwrap();
        let folder = dir.path().join("jobs").join(JOB);
        std::fs::create_dir_all(&folder).unwrap();
        let at = state::parse_iso_ms(AT).unwrap();
        assert_eq!(look(dir.path(), JOB), Ended::Other);
        let log = line(&format!("retire {JOB}: settled, idle 60m"))
            + &line(&format!("settled {JOB} (done)"));
        std::fs::write(dir.path().join("daemon.log"), log).unwrap();
        let kinds = |k: &[&str]| {
            let v = json!({"state": "done", "inFlight": {"tasks": k.len(), "kinds": k}});
            std::fs::write(folder.join("state.json"), v.to_string()).unwrap();
        };
        assert_eq!(look(dir.path(), JOB), Ended::Other);
        kinds(&["session_cron"]);
        assert_eq!(look(dir.path(), JOB), Ended::Other);
        kinds(&["local_bash"]);
        assert_eq!(look(dir.path(), JOB), Ended::Lost(at));

        let me = std::process::id();
        let mine = json!({"pid": me, "procStart": entry::proc_start(me).unwrap()});
        let mut child = std::process::Command::new("true").spawn().unwrap();
        child.wait().unwrap();
        let gone = json!({"pid": child.id(), "procStart": "Thu Jan  1 00:00:00 1970"});
        let adopt = |at: u64, shells: &[&Value]| {
            let v = json!({"writtenAtMs": at, "origin": "exit", "shells": shells});
            std::fs::write(folder.join("adopt.json"), v.to_string()).unwrap();
            look(dir.path(), JOB)
        };
        assert_eq!(adopt(at + 200, &[&mine]), Ended::Waits(at));
        assert_eq!(adopt(at + 200, &[&mine, &gone]), Ended::Due(at));
        // Of an earlier end of its process.
        assert_eq!(adopt(at - 3_600_000, &[&mine]), Ended::Lost(at));

        // A watch had ended with its process, whatever else runs on.
        kinds(&["local_bash", "monitor"]);
        assert_eq!(adopt(at + 200, &[&mine]), Ended::Lost(at));
        kinds(&["local_bash", "session_cron"]);
        assert_eq!(adopt(at + 200, &[&mine]), Ended::Waits(at));
        // The log is a new one by the time the command ends.
        std::fs::write(dir.path().join("daemon.log"), "").unwrap();
        assert_eq!(asleep(dir.path(), JOB, at), Ended::Waits(at));
        adopt(at + 200, &[&gone]);
        assert_eq!(asleep(dir.path(), JOB, at), Ended::Due(at));

        // It was started since, and finished: that is no command that ended.
        let later = line(&format!("claimed-spare {JOB} (fleet)")).replace("21:05", "22:05");
        let killed = line(&format!("settled {JOB} (killed)")).replace("21:05", "22:06");
        std::fs::write(dir.path().join("daemon.log"), later + &killed).unwrap();
        assert_eq!(asleep(dir.path(), JOB, at), Ended::Other);
        std::fs::write(dir.path().join("daemon.log"), "").unwrap();

        // Its user stopped it while it slept, which Claude Code notes nowhere.
        jobfiles::set_stopped(dir.path(), JOB);
        assert_eq!(asleep(dir.path(), JOB, at), Ended::Other);
    }

    #[test]
    fn a_process_is_known_by_its_start_in_both_forms() {
        let me = std::process::id();
        assert!(runs(me, &entry::proc_start(me).unwrap()));
        assert!(!runs(me, "Thu Jan  1 00:00:00 1970"));
        if cfg!(target_os = "linux") {
            assert!(runs(me, &ticks(me).unwrap()));
            assert!(!runs(me, "1"));
        }
    }
}
