//! Whether a session stands at a permission prompt right now, for right before the owner's words go to
//! it: they could count as the answer. In doubt, it does.

use std::path::{Path, PathBuf};

use serde_json::Value;

use super::reply::Service;
use crate::fleet::peers::entry;

/// What a session at a question dialog waits for, as Claude Code says it: words are its answer. All else
/// that it waits for is a permission prompt or a dialog that may take words for something else.
const QUESTION: &str = "input needed";
/// What the job of a session at a plan needs. It waits for the same as one at a permission prompt.
const PLAN: &str = "approve plan";

/// The session that words are for.
#[derive(Clone, Debug)]
pub struct Guard {
    pub config_dir: PathBuf,
    pub session_id: String,
    pub job_id: String,
    /// The dialog that the words name.
    pub dialog: Option<String>,
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
enum Stands {
    Prompt,
    Clear,
    /// It stood at one when that was written, if its process is still there.
    Before,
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
            Stands::Clear => true,
            Stands::Prompt => false,
            // Its process is gone, and the prompt with it: the words start it again.
            Stands::Before => service().await == Runs::No,
        }
    }

    fn stands(&self) -> Stands {
        let state = super::peek::read_state(&self.config_dir, &self.job_id);
        let of = |k: &str| state.as_ref().and_then(|s| s.get(k)?.as_str());
        let needs = of("needs").unwrap_or_default();
        // Without a word of its process.
        let before = || match state.is_none() || self.asked(needs) {
            true => Stands::Before,
            false => Stands::Clear,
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
                    if !self.takes_words(&v, needs) {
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
            return Stands::Before;
        }
        match (runs, unread) {
            (true, _) => Stands::Clear,
            // It may be the session's own.
            (false, true) => Stands::Prompt,
            (false, false) => before(),
        }
    }

    /// Whether words may go to the session whose process says `v` of itself.
    fn takes_words(&self, v: &Value, needs: &str) -> bool {
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        if text("status") != Some("waiting") {
            return true;
        }
        self.names_plan(needs) || text("waitingFor") == Some(QUESTION)
    }

    /// Whether the words are for the plan that the session shows. Whether that very one is open is asked
    /// beside this ([`super::reply::ForDialog`]).
    fn names_plan(&self, needs: &str) -> bool {
        let named = self.dialog.as_ref().is_some_and(|d| !d.is_empty());
        named && needs.trim().eq_ignore_ascii_case(PLAN)
    }

    /// Whether a job that `needs` this stands at a permission prompt, by itself.
    fn asked(&self, needs: &str) -> bool {
        crate::fleet::stall::asks_permission(needs) && !self.names_plan(needs)
    }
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

        fn stands(&self, dialog: Option<&str>) -> Stands {
            let g = Guard {
                config_dir: self.0.path().to_path_buf(),
                session_id: "s-1".into(),
                job_id: JOB.into(),
                dialog: dialog.map(Into::into),
            };
            g.stands()
        }
    }

    #[test]
    fn only_a_question_takes_words_while_a_session_waits() {
        let me = std::process::id();
        for (status, waits, needs, dialog, want) in [
            ("busy", None, "", None, Stands::Clear),
            ("idle", None, "approve Bash: ls", None, Stands::Clear),
            (
                "waiting",
                Some("input needed"),
                "answer: Go?",
                None,
                Stands::Clear,
            ),
            (
                "waiting",
                Some("permission prompt"),
                "approve Bash: ls",
                None,
                Stands::Prompt,
            ),
            // The job is written a little later.
            (
                "waiting",
                Some("permission prompt"),
                "",
                None,
                Stands::Prompt,
            ),
            // A subagent's, in front of the question that the words are for.
            (
                "waiting",
                Some("permission prompt"),
                "approve Bash: ls",
                Some("t1"),
                Stands::Prompt,
            ),
            ("waiting", Some("sandbox request"), "", None, Stands::Prompt),
            ("waiting", Some("something new"), "", None, Stands::Prompt),
            ("waiting", None, "", None, Stands::Prompt),
            // Words approve a plan as well: only those that name it.
            (
                "waiting",
                Some("permission prompt"),
                "approve plan",
                None,
                Stands::Prompt,
            ),
            (
                "waiting",
                Some("permission prompt"),
                "approve plan",
                Some(""),
                Stands::Prompt,
            ),
            (
                "waiting",
                Some("permission prompt"),
                "approve plan",
                Some("p1"),
                Stands::Clear,
            ),
        ] {
            let r = Rig::new(needs);
            r.says(
                me,
                json!({"jobId": JOB, "status": status, "waitingFor": waits}),
            );
            assert_eq!(
                r.stands(dialog),
                want,
                "{status} {waits:?} {needs} {dialog:?}"
            );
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
            r.stands(None)
        };
        assert_eq!(at("jobId", JOB), Stands::Prompt);
        assert_eq!(at("sessionId", "s-1"), Stands::Prompt);
        assert_eq!(at("sessionId", "s-2"), Stands::Prompt);
        assert_eq!(at("sessionId", "s-3"), Stands::Clear);
    }

    /// What a dead process left says nothing, so it doesn't keep the words for ever.
    #[test]
    fn a_process_that_is_gone_stands_nowhere() {
        let gone = i32::MAX as u32;
        let waits = json!({"jobId": JOB, "status": "waiting", "waitingFor": "permission prompt"});
        let r = Rig::new("");
        r.says(gone, waits.clone());
        assert_eq!(r.stands(None), Stands::Clear);
        let r = Rig::new("approve Bash: ls");
        r.says(gone, waits);
        assert_eq!(r.stands(None), Stands::Before);
        // Nor does what can't be read of it.
        let r = Rig::new("");
        std::fs::write(r.0.path().join(format!("sessions/{gone}.json")), "").unwrap();
        assert_eq!(r.stands(None), Stands::Clear);
    }

    /// Linux has another start in the file than `ps` says, and so has a process with a dead one's
    /// number: the service knows.
    #[test]
    fn a_process_that_may_be_another_is_a_doubt() {
        for (status, waits, needs, dialog, want) in [
            (
                "waiting",
                Some("permission prompt"),
                "",
                None,
                Stands::Before,
            ),
            ("waiting", Some("sandbox request"), "", None, Stands::Before),
            (
                "waiting",
                Some("permission prompt"),
                "approve plan",
                Some("p1"),
                Stands::Clear,
            ),
            ("waiting", Some("input needed"), "", None, Stands::Clear),
            ("busy", None, "approve Bash: ls", None, Stands::Clear),
        ] {
            let r = Rig::new(needs);
            let v = json!({"jobId": JOB, "status": status, "waitingFor": waits,
                "procStart": "8123456"});
            r.says(std::process::id(), v);
            assert_eq!(r.stands(dialog), want, "{status} {waits:?} {needs}");
        }
    }

    #[test]
    fn what_cannot_be_read_is_a_doubt() {
        let r = Rig::new("");
        let me = std::process::id();
        let other = r.0.path().join("sessions/x.json");
        std::fs::write(&other, "{\"jobId\":").unwrap();
        assert_eq!(r.stands(None), Stands::Prompt);
        // Another session's, when its own says where it stands.
        r.says(me, json!({"jobId": JOB, "status": "busy"}));
        assert_eq!(r.stands(None), Stands::Clear);
        // The job's own, and no process that says anything.
        std::fs::remove_file(other).unwrap();
        std::fs::remove_file(r.0.path().join(format!("sessions/{me}.json"))).unwrap();
        let job = r.0.path().join("jobs").join(JOB).join("state.json");
        std::fs::write(job, "{\"needs\":").unwrap();
        assert_eq!(r.stands(None), Stands::Before);
    }

    #[tokio::test]
    async fn a_prompt_from_before_counts_unless_the_session_does_not_run() {
        let r = Rig::new("approve Bash: ls");
        let g = Guard {
            config_dir: r.0.path().to_path_buf(),
            session_id: "s-1".into(),
            job_id: JOB.into(),
            dialog: None,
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
        }
    }
}
