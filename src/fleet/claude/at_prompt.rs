//! Whether a session stands at a permission prompt right now, for right before the owner's words go to
//! it: they could count as the answer. In doubt, it does.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::reply::Service;
use crate::fleet::peers::entry;

/// What a session at a question dialog waits for, as Claude Code says it: words are its answer. All else
/// that it waits for is a permission prompt or a dialog that may take words for something else.
const QUESTION: &str = "input needed";

/// The session that words are for.
#[derive(Clone, Debug)]
pub struct Guard {
    pub config_dir: PathBuf,
    pub session_id: String,
    pub job_id: String,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    Prompt,
    Clear,
    /// No process of it is there, and it stood at none when it ended.
    Away,
    /// It stood at one when its process ended.
    Before,
    /// It stands at one if the process with its number is its own, which can't be told.
    Doubt,
}

impl Guard {
    /// Whether words may go there now. `service`: whether the background service runs the session.
    pub(super) async fn clear<F>(&self, service: impl FnOnce() -> F) -> bool
    where
        F: std::future::Future<Output = Runs>,
    {
        let g = self.clone();
        let stands = tokio::task::spawn_blocking(move || g.stands()).await;
        match stands.unwrap_or(Stands::Prompt) {
            Stands::Clear | Stands::Away => true,
            Stands::Prompt => false,
            // Its process is gone, and the prompt with it: the words start it again.
            Stands::Before | Stands::Doubt => service().await == Runs::No,
        }
    }

    /// Whether its process is gone, for sure: nothing is open there any more, and words start it again.
    pub(super) async fn ended<F>(&self, service: impl FnOnce() -> F) -> bool
    where
        F: std::future::Future<Output = Runs>,
    {
        let g = self.clone();
        let stands = tokio::task::spawn_blocking(move || g.stands()).await;
        matches!(stands, Ok(Stands::Before | Stands::Away)) && service().await == Runs::No
    }

    fn stands(&self) -> Stands {
        let state = super::peek::read_state(&self.config_dir, &self.job_id);
        let of = |k: &str| state.as_ref().and_then(|s| s.get(k)?.as_str());
        let asked = of("needs").is_some_and(crate::fleet::stall::asks_permission);
        // Without a word of its process.
        let before = || match state.is_none() || asked {
            true => Stands::Before,
            false => Stands::Away,
        };
        let ids = [
            Some(&*self.session_id),
            of("sessionId"),
            of("resumeSessionId"),
        ];
        let its = |v: &Value| {
            let is = |k: &str| v.get(k).and_then(Value::as_str);
            is("jobId") == Some(&self.job_id)
                || (is("sessionId")).is_some_and(|s| ids.contains(&Some(s)))
        };
        let dir = self.config_dir.join("sessions");
        let files = match std::fs::read_dir(&dir) {
            Ok(files) => files,
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return before(),
            Err(_) => return Stands::Prompt,
        };
        let (mut runs, mut doubt, mut unread) = (false, false, false);
        for file in files {
            let Ok(path) = file.map(|f| f.path()) else {
                unread = true;
                continue;
            };
            if path.extension().is_none_or(|e| e != "json") {
                continue;
            }
            let pid: Option<u32> = path.file_stem().and_then(|s| s.to_str()?.parse().ok());
            // A machine that lost its power leaves files behind.
            if pid.is_some_and(|p| !entry::pid_alive(p)) {
                continue;
            }
            match read(&path) {
                Ok(Some(v)) if its(&v) && v.get("pooltimePeer").is_none() => {
                    runs = true;
                    if !takes_words(&v) {
                        match pid.is_none_or(|p| wrote(p, &v)) {
                            true => return Stands::Prompt,
                            false => doubt = true,
                        }
                    }
                }
                Ok(_) => {}
                Err(()) => unread = true,
            }
        }
        if doubt {
            return Stands::Doubt;
        }
        match (runs, unread) {
            (true, _) => Stands::Clear,
            // It may be the session's own.
            (false, true) => Stands::Prompt,
            (false, false) => before(),
        }
    }
}

/// Whether words may go to the session whose process says `v` of itself. A plan is a permission prompt
/// there, and takes none either: its own hook does.
fn takes_words(v: &Value) -> bool {
    let text = |k: &str| v.get(k).and_then(Value::as_str);
    text("status") != Some("waiting") || text("waitingFor") == Some(QUESTION)
}

/// Whether the background service runs a session.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub(super) enum Runs {
    No,
    /// Or nobody can say.
    Maybe,
}

impl Runs {
    pub(super) fn of(present: Option<bool>, service: Service) -> Runs {
        match (present, service) {
            (Some(false), _) | (None, Service::Gone) => Runs::No,
            _ => Runs::Maybe,
        }
    }
}

/// What the file at `path` says; `None` when it is gone. Claude Code may be writing it.
fn read(path: &Path) -> Result<Option<Value>, ()> {
    for again in [true, true, false] {
        match std::fs::read(path) {
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(None),
            Ok(b) => {
                if let Ok(v) = serde_json::from_slice(&b) {
                    return Ok(Some(v));
                }
            }
            Err(_) => {}
        }
        if again {
            std::thread::sleep(std::time::Duration::from_millis(5));
        }
    }
    Err(())
}

/// Whether it was the process `pid`, for sure, that wrote `v`: after a crash another one may have its
/// number. Only macOS has its start as `ps` says it: elsewhere this can't be told.
fn wrote(pid: u32, v: &Value) -> bool {
    let began = v.get("procStart").and_then(Value::as_str);
    began.is_none_or(|then| entry::proc_start(pid).is_ok_and(|now| now == then))
}

#[cfg(test)]
mod tests {
    use super::*;
    use serde_json::json;

    const JOB: &str = "aacb3435";

    struct Rig(tempfile::TempDir);

    impl Rig {
        fn new(needs: &str) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let job = dir.path().join("jobs").join(JOB);
            std::fs::create_dir_all(&job).unwrap();
            let state = json!({"sessionId": "s-1", "resumeSessionId": "s-2", "needs": needs});
            std::fs::write(job.join("state.json"), state.to_string()).unwrap();
            std::fs::create_dir_all(dir.path().join("sessions")).unwrap();
            Rig(dir)
        }

        fn says(&self, pid: u32, v: Value) {
            let file = self.0.path().join(format!("sessions/{pid}.json"));
            std::fs::write(file, v.to_string()).unwrap();
        }

        fn stands(&self) -> Stands {
            let g = Guard {
                config_dir: self.0.path().to_path_buf(),
                session_id: "s-1".into(),
                job_id: JOB.into(),
            };
            g.stands()
        }
    }

    #[test]
    fn only_a_question_takes_words_while_a_session_waits() {
        let me = std::process::id();
        let prompt = Some("permission prompt");
        for (status, waits, needs, want) in [
            ("busy", None, "", Stands::Clear),
            ("idle", None, "approve Bash: ls", Stands::Clear),
            (
                "waiting",
                Some("input needed"),
                "answer: Go?",
                Stands::Clear,
            ),
            ("waiting", prompt, "approve Bash: ls", Stands::Prompt),
            // The job is written a little later.
            ("waiting", prompt, "", Stands::Prompt),
            // Claude Code would queue them, and a plan has its own hook.
            ("waiting", prompt, "approve plan", Stands::Prompt),
            ("waiting", Some("sandbox request"), "", Stands::Prompt),
            ("waiting", Some("something new"), "", Stands::Prompt),
            ("waiting", None, "", Stands::Prompt),
        ] {
            let r = Rig::new(needs);
            r.says(
                me,
                json!({"jobId": JOB, "status": status, "waitingFor": waits}),
            );
            assert_eq!(r.stands(), want, "{status} {waits:?} {needs}");
        }
    }

    #[test]
    fn a_session_is_found_by_any_of_its_ids_and_no_other_is() {
        let at = |id: &str, v: &str| {
            let r = Rig::new("");
            r.says(
                std::process::id(),
                json!({id: v, "status": "waiting", "waitingFor": "permission prompt"}),
            );
            r.stands()
        };
        assert_eq!(at("jobId", JOB), Stands::Prompt);
        assert_eq!(at("sessionId", "s-1"), Stands::Prompt);
        assert_eq!(at("sessionId", "s-2"), Stands::Prompt);
        assert_eq!(at("sessionId", "s-3"), Stands::Away);
    }

    /// What a dead process left says nothing, so it doesn't keep the words for ever.
    #[test]
    fn a_process_that_is_gone_stands_nowhere() {
        let gone = i32::MAX as u32;
        let waits = json!({"jobId": JOB, "status": "waiting", "waitingFor": "permission prompt"});
        let r = Rig::new("");
        r.says(gone, waits.clone());
        assert_eq!(r.stands(), Stands::Away);
        let r = Rig::new("approve Bash: ls");
        r.says(gone, waits);
        assert_eq!(r.stands(), Stands::Before);
        // Nor does what can't be read of it.
        let r = Rig::new("");
        std::fs::write(r.0.path().join(format!("sessions/{gone}.json")), "").unwrap();
        assert_eq!(r.stands(), Stands::Away);
    }

    /// Linux has another start in the file than `ps` says, and so has a process with a dead one's
    /// number: the service knows.
    #[test]
    fn a_process_that_may_be_another_is_a_doubt() {
        let prompt = Some("permission prompt");
        for (status, waits, needs, want) in [
            ("waiting", prompt, "", Stands::Doubt),
            ("waiting", Some("sandbox request"), "", Stands::Doubt),
            ("waiting", Some("input needed"), "", Stands::Clear),
            ("busy", None, "approve Bash: ls", Stands::Clear),
        ] {
            let r = Rig::new(needs);
            let v = json!({"jobId": JOB, "status": status, "waitingFor": waits,
                "procStart": "8123456"});
            r.says(std::process::id(), v);
            assert_eq!(r.stands(), want, "{status} {waits:?} {needs}");
        }
    }

    #[test]
    fn what_cannot_be_read_is_a_doubt() {
        let r = Rig::new("");
        let me = std::process::id();
        let other = r.0.path().join("sessions/x.json");
        std::fs::write(&other, "{\"jobId\":").unwrap();
        assert_eq!(r.stands(), Stands::Prompt);
        // Another session's, when its own says where it stands.
        r.says(me, json!({"jobId": JOB, "status": "busy"}));
        assert_eq!(r.stands(), Stands::Clear);
        // The job's own, and no process that says anything.
        std::fs::remove_file(other).unwrap();
        std::fs::remove_file(r.0.path().join(format!("sessions/{me}.json"))).unwrap();
        let job = r.0.path().join("jobs").join(JOB).join("state.json");
        std::fs::write(job, "{\"needs\":").unwrap();
        assert_eq!(r.stands(), Stands::Before);
    }

    /// Whatever the service says: a process that is there may have it open.
    #[tokio::test]
    async fn a_session_with_a_process_has_not_ended_at_its_prompt() {
        for (status, waits) in [("waiting", Some("permission prompt")), ("busy", None)] {
            let r = Rig::new("approve plan");
            let v = json!({"jobId": JOB, "status": status, "waitingFor": waits});
            r.says(std::process::id(), v);
            let g = Guard {
                config_dir: r.0.path().to_path_buf(),
                session_id: "s-1".into(),
                job_id: JOB.into(),
            };
            assert!(!g.ended(|| async { Runs::No }).await, "{status}");
            // As on Linux, whatever its process.
            let v = json!({"jobId": JOB, "status": status, "waitingFor": waits, "procStart": "8"});
            r.says(std::process::id(), v);
            assert!(!g.ended(|| async { Runs::No }).await, "{status}");
        }
    }

    #[tokio::test]
    async fn a_prompt_from_before_counts_unless_the_session_does_not_run() {
        let r = Rig::new("approve Bash: ls");
        let g = Guard {
            config_dir: r.0.path().to_path_buf(),
            session_id: "s-1".into(),
            job_id: JOB.into(),
        };
        for (present, service, want) in [
            (Some(true), Service::Up(1), false),
            (Some(false), Service::Up(1), true),
            (None, Service::Up(1), false),
            (None, Service::Stuck, false),
            (None, Service::Gone, true),
        ] {
            let got = g.clear(|| async { Runs::of(present, service) }).await;
            assert_eq!(got, want, "{present:?} {service:?}");
            let ended = g.ended(|| async { Runs::of(present, service) }).await;
            assert_eq!(ended, want, "{present:?} {service:?}");
        }
    }
}
