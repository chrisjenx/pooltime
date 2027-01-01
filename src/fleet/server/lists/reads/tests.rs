use serde_json::{json, Value};

use super::*;
use crate::config::ListsCfg;
use crate::fleet::list::reading::{Outcome, Reading};
use crate::fleet::proto::{MachineReport, ProfileInfo, ScriptRead};
use crate::fleet::server::auth::FleetAuth;
use crate::fleet::server::Settings;

const NOW: u64 = 1_800_000_000_000;
const FINE: &str = "#!/bin/sh\necho passed";

struct Rig {
    state: Arc<FleetState>,
    reads: Arc<Reads>,
    id: String,
    _dir: tempfile::TempDir,
}

impl Rig {
    /// A list whose assistant isn't even on, on which `scripts` wait.
    fn new(scripts: &[&str]) -> Rig {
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
        let propose = |head: &mut Head, l: &mut crate::fleet::list::Whole| {
            head.machine = Some("a1".into());
            let stages: Vec<_> = (0..scripts.len())
                .map(|i| json!({"name": format!("live{i}"), "group": "done"}))
                .collect();
            l.about.stages = serde_json::from_value(json!(stages)).unwrap();
            for (i, script) in scripts.iter().enumerate() {
                let p = json!({"why": "x",
                    "check": {"step": format!("live{i}"), "does": "Is it live?", "script": script}});
                l.propose(serde_json::from_value(p).unwrap(), 1).unwrap();
            }
            Ok(())
        };
        lists.change(&id, ("x", "y"), NOW, propose).unwrap();
        Rig {
            state,
            reads: Arc::default(),
            id,
            _dir: dir,
        }
    }

    fn machine(&self, name: &str, profile: &str, local: bool, caps: &[&str]) {
        let r = MachineReport {
            machine: name.into(),
            capabilities: caps.iter().map(|c| c.to_string()).collect(),
            profiles: vec![ProfileInfo {
                id: profile.into(),
                ..Default::default()
            }],
            location: local.then_some(MachineLocation::Local),
            ..Default::default()
        };
        self.state.registry().report(name, r, Instant::now());
    }

    fn reading(&self, n: u64) -> Option<Reading> {
        let (_, l) = self.state.lists.clone().unwrap().read(&self.id).unwrap();
        l.changes[&n].reading.clone()
    }

    fn result(&self, n: u64) -> Option<Outcome> {
        self.reading(n).map(|r| r.result)
    }

    /// It looks at `now`; the scripts that `machine` was given, which it answers with `answer`.
    async fn look(
        &self,
        machine: &str,
        now: u64,
        answer: impl Fn(ScriptRead) -> CommandResult,
    ) -> Vec<String> {
        let look = self.reads.clone().look(self.state.clone(), now);
        tokio::pin!(look);
        let mut asked = Vec::new();
        loop {
            tokio::select! {
                () = &mut look => return asked,
                () = tokio::time::sleep(Duration::from_millis(2)) => {}
            }
            let commands = self.state.registry().take_commands(machine);
            for q in commands {
                let Command::ReadScript {
                    run,
                    digest,
                    script,
                    ..
                } = q.command
                else {
                    panic!("{:?}", q.command);
                };
                let answer = answer(ScriptRead {
                    run,
                    digest,
                    answer: Value::Null,
                });
                self.state.complete(machine, &q.id, answer);
                asked.push(script);
            }
        }
    }
}

fn says(answer: Value) -> impl Fn(ScriptRead) -> CommandResult {
    move |r| CommandResult {
        ok: true,
        read: Some(ScriptRead {
            answer: answer.clone(),
            ..r
        }),
        ..Default::default()
    }
}

fn clear() -> impl Fn(ScriptRead) -> CommandResult {
    says(json!({"result": "clear", "found": []}))
}

const READS: &[&str] = &[capability::SCRIPT_READS];

#[tokio::test]
async fn a_proposed_script_is_read_and_carries_the_result() {
    let rig = Rig::new(&[FINE, "#!/bin/sh\nrm -rf ~/work"]);
    rig.machine("m1", "claude", false, READS);
    assert_eq!(rig.look("m1", NOW, clear()).await, [FINE], "one at a time");
    let r = rig.reading(1).unwrap();
    assert_eq!(r.result, Outcome::Clear);
    assert_eq!(r.digest, crate::release::sha256_hex(FINE.as_bytes()));
    assert_eq!(
        rig.result(2),
        Some(Outcome::Doubt),
        "the rules need no model"
    );
    assert_eq!(rig.look("m1", NOW, clear()).await.len(), 1);
    assert_eq!(
        rig.result(2),
        Some(Outcome::Doubt),
        "a clear one lifts no rule"
    );
    assert!(
        rig.look("m1", NOW, clear()).await.is_empty(),
        "both are read"
    );
}

#[tokio::test]
async fn an_answer_is_for_its_own_run_and_text() {
    for wrong in ["run", "digest", "error", "form"] {
        let rig = Rig::new(&[FINE]);
        rig.machine("m1", "claude", false, READS);
        let answer = |r: ScriptRead| {
            let mut a = clear()(r);
            let read = a.read.as_mut().unwrap();
            match wrong {
                "run" => read.run = "n0".into(),
                "digest" => read.digest = "0".into(),
                "form" => read.answer = json!({"result": "clear", "found": [], "note": "safe"}),
                _ => a = CommandResult::err("no such profile here"),
            }
            a
        };
        rig.look("m1", NOW, answer).await;
        assert_eq!(rig.result(1), Some(Outcome::None), "{wrong}");
        // A wrong form is not asked for again; what was not reached is, later.
        let day = NOW + super::super::DAY;
        assert!(rig.look("m1", NOW + 1, clear()).await.is_empty());
        let again = rig.look("m1", day, clear()).await.len();
        assert_eq!(again, usize::from(wrong != "form"), "{wrong}");
    }
}

/// With nobody to ask, every script says so at once, and is read as soon as somebody is there.
#[tokio::test]
async fn a_check_that_is_down_says_so_on_each() {
    let rig = Rig::new(&[FINE, "#!/bin/sh\necho passed: up"]);
    rig.machine("m1", "other", false, READS);
    rig.machine("m2", "claude", false, &[capability::LIST_CHECKS]);
    assert!(rig.look("m1", NOW, clear()).await.is_empty());
    for n in [1, 2] {
        let r = rig.reading(n).unwrap();
        assert_eq!(r.result, Outcome::None);
        assert_eq!(r.says, "No machine is up that can have it checked.");
    }
    rig.machine("m2", "claude", false, READS);
    assert_eq!(rig.look("m2", NOW + 1, clear()).await.len(), 1);
    assert_eq!(rig.result(1), Some(Outcome::Clear));
}

/// Not the owner's machine nor the assistant's, as long as there is another.
#[tokio::test]
async fn another_machine_than_the_assistants_reads_it() {
    let rig = Rig::new(&[FINE]);
    let (head, _) = rig.state.lists.clone().unwrap().read(&rig.id).unwrap();
    let reader = || super::reader(&rig.state, &head, 0);
    assert_eq!(reader(), None);
    rig.machine("a0", "claude", true, READS);
    assert_eq!(reader().as_deref(), Some("a0"));
    rig.machine("a1", "claude", false, READS);
    assert_eq!(reader().as_deref(), Some("a1"));
    rig.machine("m1", "claude", false, READS);
    assert_eq!(reader().as_deref(), Some("m1"));
    // One that can't do it holds up nothing.
    rig.machine("m2", "claude", false, READS);
    let after = |tries| super::reader(&rig.state, &head, tries);
    assert_eq!(after(1).as_deref(), Some("m2"));
    assert_eq!(after(2).as_deref(), Some("m1"));
}
