//! Has the scripts that the owner approved ([`crate::fleet::list::checks`]) run by a machine that has the
//! list's project: one at a time for each list, every ten minutes, and every hour once one has said the same
//! for a day. An answer counts for that one run, and only while the list still waits for just that.

use std::collections::{HashMap, HashSet};
use std::sync::{Mutex, OnceLock};
use std::time::Duration;

use super::news::on_lists;
use super::pulls::{note, repo, who_has, GOOD};
use super::{Head, DAY};
use crate::fleet::agent::checks::LIMIT;
use crate::fleet::list::checks::{Run, Says};
use crate::fleet::list::{Running, Whole};
use crate::fleet::proto::{capability, Command, CommandResult};
use crate::fleet::server::FleetState;

const EVERY: u64 = 10 * 60 * 1000;
const HOUR: u64 = 3600 * 1000;
/// How long the machine may take beside the script's own time.
const MORE: Duration = Duration::from_secs(30);

/// Which scripts ran when. A server that starts anew runs each once more.
#[derive(Default)]
pub(super) struct Checks {
    /// By list, request and stage.
    ran: Mutex<HashMap<(String, u64, String), u64>>,
    /// When it first looked.
    began: OnceLock<u64>,
    /// The lists that one runs for.
    busy: Mutex<HashSet<String>>,
}

fn locked<T>(m: &Mutex<T>) -> std::sync::MutexGuard<'_, T> {
    m.lock().unwrap_or_else(|e| e.into_inner())
}

/// Takes its list off the busy ones, however it ends.
struct Busy<'a>(&'a Checks, &'a str);

impl Drop for Busy<'_> {
    fn drop(&mut self) {
        locked(&self.0.busy).remove(self.1);
    }
}

impl Checks {
    /// Run the script that is due the longest, and say why those that can't run don't.
    pub async fn look(&self, state: &FleetState, head: &Head, l: &Whole, now: u64) {
        if !locked(&self.busy).insert(head.id.clone()) {
            return;
        }
        let _busy = Busy(self, &head.id);
        let mut due = Vec::new();
        let mut not = Vec::new();
        for (n, stage, run) in l.runs() {
            match run {
                Ok(run) => due.push(run),
                Err(why) => not.push((n, stage, why)),
            }
        }
        if !not.is_empty() {
            note(state, head, l, move |l| {
                for (n, stage, why) in &not {
                    l.checked(*n, stage, Says::Unknown(why.clone()), now);
                }
            })
            .await;
        }
        let began = *self.began.get_or_init(|| now);
        // Not by its links, or a list that changes them all the time would run it all the time.
        let key = |run: &Run| (head.id.clone(), run.request, run.stage.clone());
        let last = |run: &Run| locked(&self.ran).get(&key(run)).copied();
        let every = |run: &Run| {
            let said = l.requests[&run.request].waiting.get(&run.stage);
            match said.is_some_and(|w| now.saturating_sub(w.at) >= DAY) {
                true => HOUR,
                false => EVERY,
            }
        };
        due.retain(|r| last(r).is_none_or(|at| now.saturating_sub(at) >= every(r)));
        let Some(run) = due.into_iter().min_by_key(|r| last(r).unwrap_or(0)) else {
            return;
        };
        let own = repo(&head.project);
        let machine = match able(state, &head.project) {
            // Another one each hour.
            Ok(mut all) => {
                let n = (now / HOUR) as usize % all.len();
                all.swap_remove(n)
            }
            Err(why) => {
                // What it said a while ago is worth more, also before this server started.
                let waits = l.requests[&run.request].waiting.get(&run.stage);
                let said = waits.is_some_and(|w| w.about.is_some());
                let at = last(&run).filter(|_| said).or(said.then_some(began));
                if at.is_none_or(|at| now.saturating_sub(at) >= GOOD) {
                    note(state, head, l, move |l| l.nobody_runs(&run, &why, now)).await;
                }
                return;
            }
        };
        {
            let mut ran = locked(&self.ran);
            ran.retain(|_, at| now.saturating_sub(*at) < DAY);
            ran.insert(key(&run), now);
        }
        let id = crate::util::random_hex(16);
        let command = Command::RunCheck {
            run: id.clone(),
            project: head.project.clone(),
            profile: head.profile.clone(),
            script: run.script.clone(),
            digest: run.digest.clone(),
            request: format!("R{}", run.request),
            links: run.links.clone(),
        };
        let answer = state.call(&machine, command, LIMIT + MORE).await.ok();
        let says = said(answer, &id, &run.digest, &machine);
        let (list, who) = (head.id.clone(), format!("machine {machine}"));
        on_lists(state, move |l| {
            l.change(&list, (&who, "ran a check"), now, |_, l| {
                // Not one that was paused meanwhile: it runs again after.
                if l.about.running == Running::On {
                    l.ran(&run, says, &own.unwrap_or_default(), now);
                }
                Ok(())
            })
        })
        .await;
    }
}

/// The machines that are up and may run the scripts of a list of `project`, at least one, or why there is
/// none. One that the owner works at only where there is no other.
fn able(state: &FleetState, project: &str) -> Result<Vec<String>, String> {
    let Some(repo) = repo(project) else {
        return Err("the project of this list is not on GitHub".into());
    };
    let mut all = who_has(state, &repo, capability::LIST_CHECKS, false)?;
    let first = all[0].0;
    all.retain(|(local, _)| *local == first);
    Ok(all.into_iter().map(|(_, name)| name).collect())
}

/// The machines that are up and may come to run a script of a list of `project`, for its owner to see: those
/// that they work at are last, as [`able`] takes them once no other is up.
pub(in crate::fleet::server) fn runs_on(state: &FleetState, project: &str) -> Vec<String> {
    let all = repo(project).map(|r| who_has(state, &r, capability::LIST_CHECKS, false));
    let all = all.and_then(Result::ok).unwrap_or_default();
    all.into_iter().map(|(_, name)| name).collect()
}

/// What `machine` said of run `id`. Whatever isn't a clear answer to just that passes nothing.
fn said(answer: Option<CommandResult>, id: &str, digest: &str, machine: &str) -> Says {
    let Some(answer) = answer else {
        return Says::Unknown(format!("{machine} gave no answer in time"));
    };
    let its = answer.check.filter(|_| answer.ok);
    let Some(c) = its.filter(|c| c.run == id && c.digest == digest) else {
        let why = answer.error.unwrap_or_else(|| "another answer".into());
        return Says::Unknown(format!("not run on {machine}: {why}"));
    };
    match c.said.as_str() {
        "passed" => Says::Passed(c.why),
        "not yet" => Says::NotYet(c.why),
        _ => Says::Unknown(c.why),
    }
}

#[cfg(test)]
mod tests {
    use std::sync::Arc;
    use std::time::Instant;

    use serde_json::json;

    use super::*;
    use crate::config::ListsCfg;
    use crate::fleet::list::levels::Said;
    use crate::fleet::list::Request;
    use crate::fleet::proto::{CheckSaid, MachineReport, Repo};
    use crate::fleet::server::auth::FleetAuth;
    use crate::fleet::server::Settings;

    const NOW: u64 = 1_800_000_000_000;
    const MINUTE: u64 = 60 * 1000;
    const SCRIPT: &str = "#!/bin/sh\necho passed";

    struct Rig {
        state: Arc<FleetState>,
        checks: Checks,
        id: String,
        _dir: tempfile::TempDir,
    }

    impl Rig {
        /// A list that whose stage `live` has a script, approved or only proposed.
        fn new(approved: bool) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            let db = dir.path().join("fleet.db");
            let settings = Settings {
                stale_after: Duration::from_secs(3600),
                fleet_db: Some(db.clone()),
                lists: Some(ListsCfg::default()),
                ..Settings::default()
            };
            let state = FleetState::new(FleetAuth::open(&db).unwrap(), settings);
            let lists = state.lists.clone().unwrap();
            let id = lists.make("claude", "acme/shop", "Shop", 1).unwrap().id;
            let rig = Rig {
                state,
                checks: Checks::default(),
                id,
                _dir: dir,
            };
            rig.change(|l| {
                l.about.running = Running::On;
                let stage = json!([{"name": "live", "group": "done"}]);
                l.about.stages = serde_json::from_value(stage).unwrap();
                let p = json!({"why": "x",
                    "check": {"step": "live", "does": "Is it live?", "script": SCRIPT}});
                l.propose(serde_json::from_value(p).unwrap(), 1).unwrap();
                if approved {
                    l.answer_change(1, Said::Yes, None, "desk", 2).unwrap();
                }
                let r = json!({"title": "Paint", "words": "x", "asked_at": 1, "begun_at": 1,
                    "links": ["https://github.com/acme/shop/pull/7"]});
                l.requests.insert(1, serde_json::from_value(r).unwrap());
            });
            rig
        }

        fn change(&self, f: impl FnOnce(&mut Whole)) {
            let lists = self.state.lists.clone().unwrap();
            let apply = |_: &mut Head, l: &mut Whole| {
                f(l);
                Ok(())
            };
            lists.change(&self.id, ("x", "y"), NOW, apply).unwrap();
        }

        fn request(&self) -> Request {
            let lists = self.state.lists.clone().unwrap();
            lists.read(&self.id).unwrap().1.requests[&1].clone()
        }

        fn why(&self) -> String {
            self.request().waiting["live"].why.clone()
        }

        fn machine(&self, name: &str, project: &str, caps: &[&str]) {
            let repo = Repo {
                name: "shop".into(),
                path: "~/git/shop".into(),
                project: Some(project.into()),
            };
            let r = MachineReport {
                machine: name.into(),
                capabilities: caps.iter().map(|c| c.to_string()).collect(),
                repos: vec![repo],
                ..Default::default()
            };
            self.state.registry().report(name, r, Instant::now());
        }

        /// It looks at `now`; what `m1` was asked to run, which it answers with `answer`.
        async fn look(
            &self,
            now: u64,
            answer: impl Fn(&str, &str) -> CommandResult,
        ) -> Vec<Command> {
            let (head, list) = self.state.lists.clone().unwrap().read(&self.id).unwrap();
            let look = self.checks.look(&self.state, &head, &list, now);
            tokio::pin!(look);
            let mut asked = Vec::new();
            loop {
                tokio::select! {
                    () = &mut look => return asked,
                    () = tokio::time::sleep(Duration::from_millis(2)) => {}
                }
                let commands = self.state.registry().take_commands("m1");
                for q in commands {
                    if let Command::RunCheck { run, digest, .. } = &q.command {
                        let answer = answer(run, digest);
                        self.state.complete("m1", &q.id, answer);
                    }
                    asked.push(q.command);
                }
            }
        }
    }

    fn says(said: &str, why: &str) -> impl Fn(&str, &str) -> CommandResult {
        let (said, why) = (said.to_owned(), why.to_owned());
        move |run, digest| CommandResult {
            ok: true,
            check: Some(CheckSaid {
                run: run.into(),
                digest: digest.into(),
                said: said.clone(),
                why: why.clone(),
            }),
            ..Default::default()
        }
    }

    /// "Done when" of part 5, on the server: the approved script is run and passes its stage, one that isn't
    /// approved or was changed is sent to nobody.
    #[tokio::test]
    async fn only_an_approved_script_is_sent_to_a_machine() {
        let rig = Rig::new(false);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        assert!(rig.look(NOW, says("passed", "")).await.is_empty());
        assert!(
            rig.request().waiting.is_empty(),
            "a session's word is enough"
        );

        let rig = Rig::new(true);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        rig.change(|l| l.about.checks.get_mut("live").unwrap().script += "\ntrue");
        assert!(rig.look(NOW, says("passed", "")).await.is_empty());
        assert!(rig.why().contains("not as it was approved"));

        let rig = Rig::new(true);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        let asked = rig.look(NOW, says("not yet", "v1 is live")).await;
        let Command::RunCheck {
            script,
            digest,
            links,
            request,
            ..
        } = &asked[0]
        else {
            panic!("{asked:?}");
        };
        assert_eq!(script, SCRIPT);
        assert_eq!(*digest, crate::release::sha256_hex(SCRIPT.as_bytes()));
        assert_eq!((links.len(), request.as_str()), (1, "R1"));
        assert_eq!(rig.why(), "live: v1 is live");
        // Every ten minutes, and every hour once it has said the same for a day.
        let soon = rig.look(NOW + 9 * MINUTE, says("passed", "")).await;
        assert!(soon.is_empty());
        let day = NOW + DAY + MINUTE;
        assert_eq!(rig.look(day, says("not yet", "v1 is live")).await.len(), 1);
        assert!(rig
            .look(day + 11 * MINUTE, says("passed", ""))
            .await
            .is_empty());
        rig.look(day + HOUR, says("passed", "v2 is live")).await;
        assert_eq!(rig.request().passed["live"].proof, "live on #7: v2 is live");
    }

    #[tokio::test]
    async fn an_answer_is_for_its_own_run() {
        for (answer, why) in [
            (None, "another answer"),
            (Some("run"), "another answer"),
            (Some("digest"), "another answer"),
            (Some("error"), "acme/shop is not on m1"),
        ] {
            let rig = Rig::new(true);
            rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
            let wrong = |run: &str, digest: &str| {
                let mut r = says("passed", "")(run, digest);
                match answer {
                    None => r.check = None,
                    Some("run") => r.check.as_mut().unwrap().run = "n0".into(),
                    Some("digest") => r.check.as_mut().unwrap().digest = "0".into(),
                    _ => r = CommandResult::err("acme/shop is not on m1"),
                }
                r
            };
            assert_eq!(rig.look(NOW, wrong).await.len(), 1);
            assert!(rig.request().passed.is_empty());
            assert_eq!(rig.why(), format!("live: not run on m1: {why}"));
        }
        // Paused while it ran: that says nothing any more.
        let rig = Rig::new(true);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        let pause = |run: &str, digest: &str| {
            rig.change(|l| l.about.running = Running::Paused);
            says("passed", "")(run, digest)
        };
        rig.look(NOW, pause).await;
        assert!(rig.request().passed.is_empty());
    }

    #[tokio::test]
    async fn a_machine_that_cant_run_it_says_so() {
        let rig = Rig::new(true);
        let nobody = || says("passed", "");
        assert!(rig.look(NOW, nobody()).await.is_empty());
        assert_eq!(rig.why(), "live: no machine that is up has acme/shop");
        rig.machine("m1", "acme/other", &[capability::LIST_CHECKS]);
        assert!(rig.look(NOW, nobody()).await.is_empty());
        assert_eq!(rig.why(), "live: no machine that is up has acme/shop");
        rig.machine("m1", "Acme/Shop", &[capability::PULLS]);
        assert!(rig.look(NOW, nobody()).await.is_empty());
        let old = "live: the pooltime on m1 is too old to run checks: update it";
        assert_eq!(rig.why(), old);
        // What was said last stays for a while, and then that nobody can say it now.
        rig.change(|l| {
            let run = l.runs().remove(0).2.unwrap();
            l.ran(&run, Says::NotYet("v1 is live".into()), "acme/shop", NOW);
        });
        rig.look(NOW + MINUTE, nobody()).await;
        assert_eq!(rig.why(), "live: v1 is live");
        rig.look(NOW + GOOD, nobody()).await;
        assert_eq!(rig.why(), old);
    }

    /// The owner's own machine is left alone while another has the project.
    #[tokio::test]
    async fn the_machine_that_the_owner_works_at_comes_last() {
        let rig = Rig::new(true);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        let at_m1 = rig.state.registry().report_of("m1").unwrap().clone();
        let a0 = MachineReport {
            machine: "a0".into(),
            location: Some(crate::fleet::proto::MachineLocation::Local),
            ..at_m1
        };
        rig.state.registry().report("a0", a0, Instant::now());
        for hour in 0..4 {
            let asked = rig.look(NOW + hour * HOUR, says("not yet", "x")).await;
            assert_eq!(asked.len(), 1, "{hour}");
        }
    }

    #[tokio::test]
    async fn other_links_dont_make_it_run_sooner() {
        let rig = Rig::new(true);
        rig.machine("m1", "acme/shop", &[capability::LIST_CHECKS]);
        for n in 0..5 {
            rig.change(|l| {
                let r = l.requests.get_mut(&1).unwrap();
                r.links = vec![format!("https://github.com/acme/shop/pull/{n}")];
            });
            let asked = rig.look(NOW + n, says("not yet", "x")).await;
            assert_eq!(asked.len(), usize::from(n == 0));
        }
    }
}
