use std::path::Path;

use serde_json::json;

use super::*;
use crate::config::ListsCfg;

use crate::fleet::proto::{
    capability, Activity, Command, CommandResult, MachineReport, PeerEntry, PEER_ASLEEP,
};
use crate::fleet::server::auth::FleetAuth;
use crate::fleet::server::Settings;

const NOW: u64 = 1_800_000_000_000;
const SECOND: u64 = 1000;
const MINUTE: u64 = 60 * SECOND;
const HOUR: u64 = 60 * MINUTE;

fn session(id: &str, state: SessionState, status: Option<SessionStatus>) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        job_id: format!("job-{id}"),
        name: format!("Shop:{id}"),
        profile: Some("claude".into()),
        project: "acme/shop".into(),
        state,
        status,
        ..Default::default()
    }
}

/// A list, the machine its assistant `a1` is on, and what that machine was handed.
struct Rig {
    state: Arc<FleetState>,
    teller: Arc<Teller>,
    id: String,
    /// The sessions as `m1` last reported them.
    there: Mutex<Vec<SessionInfo>>,
    _dir: tempfile::TempDir,
}

/// What a machine does with a message.
#[derive(Clone)]
enum Takes {
    Yes,
    No(&'static str),
    /// It never fetches it.
    Never,
}

impl Rig {
    fn new(running: Running) -> Rig {
        let dir = tempfile::tempdir().unwrap();
        let state = state(dir.path());
        let lists = state.lists.clone().unwrap();
        let id = lists.make("claude", "acme/shop", "Shop", NOW).unwrap().id;
        let rig = Rig {
            state,
            teller: Arc::new(Teller::new(Duration::from_millis(1500))),
            id,
            there: Mutex::default(),
            _dir: dir,
        };
        rig.change(|h, l| {
            h.machine = Some("m1".into());
            l.about.assistant = Some("a1".into());
            l.about.running = running;
        });
        rig.report(vec![idle("a1")]);
        rig
    }

    fn change(&self, f: impl FnOnce(&mut Head, &mut Whole)) {
        let lists = self.state.lists.clone().unwrap();
        lists
            .change(&self.id, ("x", "y"), NOW, |h, l| {
                f(h, l);
                Ok(())
            })
            .unwrap();
    }

    fn run(&self, running: Running) {
        self.change(|_, l| l.about.running = running);
    }

    /// The owner says something at `at`.
    fn say(&self, at: u64) {
        let m = json!({"text": "paint the shed", "at": at, "source": "pressed"});
        self.change(|_, l| {
            l.hear(serde_json::from_value(m).unwrap());
        });
    }

    /// An open request with `who` on it.
    fn request(&self, who: &str) {
        let r = json!({"title": "Coupon <twice>", "words": "x", "asked_at": 1,
            "who": [{"id": who, "name": format!("Shop:{who}")}]});
        self.change(|_, l| {
            l.last.request += 1;
            let r = serde_json::from_value(r).unwrap();
            l.requests.insert(l.last.request, r);
        });
    }

    fn report(&self, sessions: Vec<SessionInfo>) {
        report(&self.state, &sessions);
        let lists = self.state.lists.clone().unwrap();
        lists.wanted("m1", &sessions, NOW).unwrap();
        *self.there.lock().unwrap() = sessions;
    }

    /// It looks at `now`: what the assistant was sent, and for each whether it may be started.
    async fn look(&self, now: u64, takes: Takes) -> Vec<(String, bool)> {
        let told: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let (s, out) = (self.state.clone(), told.clone());
        let machine = tokio::spawn(async move {
            loop {
                let commands = match takes {
                    Takes::Never => Vec::new(),
                    _ => s.registry().take_commands("m1"),
                };
                for q in commands {
                    if let Command::PeerDeliver { line, wakes, .. } = &q.command {
                        let line = crate::fleet::peers::line::parse(line).unwrap();
                        out.lock().unwrap().push((format!("{line:?}"), *wakes));
                    }
                    let answer = match takes {
                        Takes::No(why) => CommandResult::err(why),
                        _ => CommandResult {
                            ok: true,
                            ..Default::default()
                        },
                    };
                    s.complete("m1", &q.id, answer);
                }
                tokio::time::sleep(Duration::from_millis(2)).await;
            }
        });
        self.teller.look(&self.state, now).await.join_all().await;
        machine.abort();
        let told = told.lock().unwrap().clone();
        told
    }

    async fn hears(&self, now: u64) -> bool {
        !self.look(now, Takes::Yes).await.is_empty()
    }

    fn shown(&self, now: u64) {
        let lists = self.state.lists.clone().unwrap();
        lists.shown(&self.id, now).unwrap();
    }

    fn flag(&self) -> Option<String> {
        let s = self.state.registry().listed("a1", Instant::now())?;
        s.info.needs_you.map(|f| f.what)
    }
}

fn state(dir: &Path) -> Arc<FleetState> {
    let auth = FleetAuth::open(&dir.join("fleet.db")).unwrap();
    FleetState::new(
        auth,
        Settings {
            stale_after: Duration::from_secs(3600),
            fleet_db: Some(dir.join("fleet.db")),
            lists: Some(ListsCfg::default()),
            ..Settings::default()
        },
    )
}

fn report(st: &FleetState, sessions: &[SessionInfo]) {
    let r = MachineReport {
        machine: "m1".into(),
        capabilities: [
            capability::PEERS,
            capability::PEERS_INBOUND,
            capability::OWNER_WORDS,
        ]
        .map(Into::into)
        .to_vec(),
        sessions: sessions.to_vec(),
        ..Default::default()
    };
    st.registry().report("m1", r, Instant::now());
}

fn idle(id: &str) -> SessionInfo {
    session(id, SessionState::Done, Some(SessionStatus::Idle))
}

/// What is left of a session whose process is gone.
fn without_process(id: &str, state: SessionState) -> SessionInfo {
    session(id, state, None)
}

/// "Done when" of #661: a killed one is back at the next news, one that is off stays so.
#[tokio::test]
async fn a_killed_assistant_is_started_for_its_news_and_one_that_is_off_is_not() {
    // Killed or crashed; put to sleep after an hour; and in a turn or at a dialog when it was killed.
    let at_dialog = SessionInfo {
        dialog: Some("d1".into()),
        dialog_ended: true,
        needs: Some("answer: Which one?".into()),
        ..without_process("a1", SessionState::Blocked)
    };
    for was in [
        without_process("a1", SessionState::Failed),
        without_process("a1", SessionState::Done),
        without_process("a1", SessionState::Working),
        at_dialog,
    ] {
        for running in [Running::Off, Running::Paused, Running::SettingUp] {
            let rig = Rig::new(running);
            rig.report(vec![was.clone()]);
            rig.say(NOW);
            for now in [NOW, NOW + HOUR, NOW + 30 * HOUR] {
                assert!(!rig.hears(now).await, "{running:?} {:?}", was.state);
            }
            assert_eq!(rig.flag(), None, "{running:?}");
            // What came up meanwhile is told once it goes on.
            rig.run(Running::On);
            assert!(rig.hears(NOW + 31 * HOUR).await, "{running:?}");
        }
        let rig = Rig::new(Running::On);
        rig.report(vec![was.clone()]);
        assert!(!rig.hears(NOW).await, "there is no news");
        rig.say(NOW);
        let told = rig.look(NOW, Takes::Yes).await;
        assert_eq!(told.len(), 1, "{:?}", was.state);
        let (text, wakes) = &told[0];
        assert!(*wakes, "it is started for it");
        assert!(text.contains("M1: your user wrote to you"), "{text}");
        assert!(!text.contains("shed"), "never their words");
        assert!(text.contains("[pooltime] This automatic notice is from pooltime"));
    }
}

#[tokio::test]
async fn one_that_somebody_stopped_stays_so_and_its_owner_hears_of_it_once() {
    let rig = Rig::new(Running::On);
    rig.report(vec![without_process("a1", SessionState::Stopped)]);
    assert!(!rig.hears(NOW).await);
    rig.say(NOW);
    assert!(!rig.hears(NOW + MINUTE).await);
    assert_eq!(rig.flag(), None, "they stopped it just now");
    assert!(!rig.hears(NOW + 11 * MINUTE).await);
    assert_eq!(rig.flag().as_deref(), Some(START_IT));
    // They saw it, and leave it as it is.
    rig.state.settle_flag("a1").unwrap();
    assert!(!rig.hears(NOW + HOUR).await);
    assert_eq!(rig.flag(), None);
    // They start it again.
    rig.report(vec![idle("a1")]);
    assert!(rig.hears(NOW + 2 * HOUR).await);
}

#[tokio::test]
async fn a_pause_takes_back_what_no_machine_fetched_yet() {
    let rig = Rig::new(Running::On);
    rig.say(NOW);
    let pause = async {
        tokio::time::sleep(Duration::from_millis(200)).await;
        rig.run(Running::Paused);
    };
    let (told, ()) = tokio::join!(rig.look(NOW, Takes::Never), pause);
    assert!(told.is_empty());
    assert!(rig.state.registry().take_commands("m1").is_empty());
    // It was no failure, and is told at once after the pause.
    rig.run(Running::On);
    assert!(rig.hears(NOW + SECOND).await);
}

/// So that an old notice is not kept as told when it wasn't.
#[tokio::test]
async fn what_a_machine_fetched_before_a_pause_is_as_the_machine_says() {
    let rig = Rig::new(Running::On);
    let to = || rig.state.registry().listed("a1", Instant::now()).unwrap();
    for ok in [true, false] {
        let answers = async {
            tokio::time::sleep(Duration::from_millis(100)).await;
            let fetched = rig.state.registry().take_commands("m1");
            tokio::time::sleep(Duration::from_millis(1500)).await;
            let answer = match ok {
                true => CommandResult {
                    ok,
                    ..Default::default()
                },
                false => CommandResult::err("it did not start"),
            };
            rig.state.complete("m1", &fetched[0].id, answer);
        };
        let still = || std::future::ready(false);
        let s = to();
        let sent = send(&rig.state, &s, "x", true, Duration::from_secs(10), still);
        let (sent, ()) = tokio::join!(sent, answers);
        assert_eq!(sent.is_ok(), ok, "{sent:?}");
    }
}

#[tokio::test]
async fn at_a_dialog_in_a_turn_or_on_its_way_it_isnt_disturbed() {
    let busy = session("a1", SessionState::Working, Some(SessionStatus::Busy));
    let dialog = SessionInfo {
        dialog: Some("d1".into()),
        ..idle("a1")
    };
    let waits = session("a1", SessionState::Blocked, Some(SessionStatus::Waiting));
    let moves = SessionInfo {
        moving: serde_json::from_value(json!({"move_id": "m1", "to": "m2", "from": "m1",
            "step": "running", "started_at": ""}))
        .ok(),
        ..idle("a1")
    };
    for (why, s, then) in [
        ("a turn", busy, true),
        ("a dialog", dialog, false),
        ("a prompt", waits, false),
        ("a move", moves, false),
    ] {
        let rig = Rig::new(Running::On);
        rig.report(vec![s]);
        rig.say(NOW);
        assert!(!rig.hears(NOW).await, "{why}");
        // Their words go into a long turn.
        assert_eq!(rig.hears(NOW + 5 * MINUTE).await, then, "{why}");
    }
    // A command that it left in the background is no turn.
    let rig = Rig::new(Running::On);
    let shell = session("a1", SessionState::Working, Some(SessionStatus::Busy));
    let peer = PeerEntry {
        profile: "claude".into(),
        session_id: "a1".into(),
        job_id: "job-a1".into(),
        name: "a1".into(),
        status: "shell".into(),
        kind: "bg".into(),
        cwd: String::new(),
        started_at: None,
    };
    assert_ne!(peer.status, PEER_ASLEEP);
    let r = MachineReport {
        machine: "m1".into(),
        capabilities: vec![capability::PEERS.into(), capability::PEERS_INBOUND.into()],
        sessions: vec![shell],
        peers: vec![peer],
        ..Default::default()
    };
    rig.state.registry().report("m1", r, Instant::now());
    rig.say(NOW);
    assert!(rig.hears(NOW).await);
}

#[tokio::test]
async fn how_the_sessions_on_requests_are_is_told_once_and_others_are_not_looked_at() {
    let finished = |id: &str| SessionInfo {
        finished_at: Some(NOW),
        ..idle(id)
    };
    let slept = |since| SessionInfo {
        activity: Some(Activity {
            kind: ActivityKind::Idle,
            since: Some(since),
            ..Default::default()
        }),
        ..session("w1", SessionState::Working, Some(SessionStatus::Idle))
    };
    let scheduled = SessionInfo {
        scheduled: Some(true),
        ..finished("w1")
    };
    let failed = without_process("w1", SessionState::Failed);
    for (s, line) in [
        (finished("w1"), Some("is done")),
        (failed, Some("ended before it was done")),
        (slept(NOW - HOUR), Some("has done nothing for 20 minutes")),
        (slept(NOW + 5 * MINUTE), None),
        (scheduled, None),
    ] {
        let rig = Rig::new(Running::On);
        rig.report(vec![idle("a1"), s.clone(), finished("other")]);
        rig.state.tag("w1", Some(Default::default())).unwrap();
        assert!(!rig.hears(NOW).await, "on no request");
        rig.request("w1");
        rig.look(NOW, Takes::Yes).await;
        rig.shown(NOW + SECOND);
        let told = rig.look(NOW + 2 * MINUTE, Takes::Yes).await;
        let all = rig.look(NOW + 3 * MINUTE, Takes::Yes).await;
        assert!(all.is_empty(), "once");
        // The idle one was told at the first look already.
        let Some(line) = line else {
            assert!(told.is_empty(), "{told:?}");
            continue;
        };
        let lists = rig.state.lists.clone().unwrap();
        let desk = &lists.offices(NOW + 3 * MINUTE).unwrap()[0].desk;
        assert_eq!(desk.told.len(), 1, "{line}");
        if let Some((text, _)) = told.first() {
            assert!(text.contains(line), "{text}");
            assert!(text.contains(r#"R1 \"Coupon ?twice?\""#), "{text}");
            assert!(!text.contains("other"));
        }
    }
}

/// pooltime removes a finished automated session after half an hour.
#[tokio::test]
async fn a_result_is_told_also_when_its_session_is_gone_by_then() {
    let rig = Rig::new(Running::On);
    rig.report(vec![idle("a1"), idle("w1")]);
    rig.request("w1");
    rig.report(vec![idle("a1")]);
    assert!(!rig.hears(NOW).await);
    let told = rig.look(NOW + 4 * MINUTE, Takes::Yes).await;
    assert!(told[0].0.contains("is gone, and the request is still open"));
    // Not where its machine is only away.
    let rig = Rig::new(Running::On);
    rig.report(vec![idle("a1"), idle("w1")]);
    rig.request("w1");
    let lists = rig.state.lists.clone().unwrap();
    let w1 = idle("w1");
    lists.wanted("m2", &[w1], NOW + SECOND).unwrap();
    rig.report(vec![idle("a1")]);
    let sql = "DELETE FROM list_sessions WHERE session = 'w1' AND machine = 'm1'";
    lists.conn().execute(sql, []).unwrap();
    rig.look(NOW, Takes::Yes).await;
    assert!(!rig.hears(NOW + 4 * MINUTE).await);
}

#[tokio::test]
async fn one_that_doesnt_start_is_tried_again_and_its_owner_told_once() {
    let rig = Rig::new(Running::On);
    rig.report(vec![without_process("a1", SessionState::Failed)]);
    rig.say(NOW);
    let no = Takes::No("that session is asleep and did not start: its folder is gone");
    assert_eq!(rig.look(NOW, no.clone()).await.len(), 1);
    // Tries are counted by this machine's clock.
    let now = now_ms();
    assert!(rig.look(now + MINUTE, no.clone()).await.is_empty());
    assert_eq!(rig.look(now + 4 * MINUTE, no.clone()).await.len(), 1);
    assert_eq!(rig.flag(), None);
    assert_eq!(rig.look(now + 8 * MINUTE, no.clone()).await.len(), 1);
    assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
    assert!(
        rig.look(now + 20 * MINUTE, no).await.is_empty(),
        "seldom now"
    );
    assert!(rig.hears(now + 2 * HOUR).await, "nothing is lost");
    rig.shown(now + 2 * HOUR + SECOND);
    rig.look(now + 2 * HOUR + MINUTE, Takes::Yes).await;
    assert_eq!(rig.flag(), None, "it is all right again");
    // A profile that takes no messages: they hear of it at once.
    let rig = Rig::new(Running::On);
    rig.say(NOW);
    let holds = "refused: that profile holds messages for its owner to accept";
    rig.look(NOW, Takes::No(holds)).await;
    assert_eq!(rig.flag().as_deref(), Some(HOLDS));
}

#[tokio::test]
async fn one_that_did_not_start_is_told_at_once_when_it_is_back_another_way() {
    // As the store notes a try that failed.
    let now = now_ms();
    let fails = Takes::No("that session is asleep and did not start: x");
    let gone = || vec![without_process("a1", SessionState::Failed)];
    for looks in [true, false] {
        let rig = Rig::new(Running::On);
        rig.report(gone());
        rig.say(now);
        for m in [1, 5, 9] {
            rig.look(now + m * MINUTE, fails.clone()).await;
        }
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
        assert!(!rig.hears(now + 12 * MINUTE).await, "seldom");
        // Its owner opened it.
        rig.report(vec![idle("a1")]);
        if looks {
            rig.shown(now + 13 * MINUTE);
        } else {
            assert!(!rig.hears(now + 13 * MINUTE).await);
            assert!(!rig.hears(now + 14 * MINUTE).await, "seen to be up");
        }
        rig.say(now + 14 * MINUTE + SECOND);
        assert!(rig.hears(now + 14 * MINUTE + 5 * SECOND).await, "{looks}");
        rig.shown(now + 15 * MINUTE);
        rig.look(now + 16 * MINUTE, Takes::Yes).await;
        assert_eq!(rig.flag(), None);
    }
    // Also where the server was started again meanwhile.
    let mut rig = Rig::new(Running::On);
    rig.report(gone());
    rig.say(now);
    for m in [1, 5, 9] {
        rig.look(now + m * MINUTE, fails.clone()).await;
    }
    rig.teller = Arc::new(Teller::new(Duration::from_millis(200)));
    rig.report(vec![idle("a1")]);
    assert!(!rig.hears(now + 10 * MINUTE).await);
    assert!(!rig.hears(now + 11 * MINUTE).await);
    assert!(rig.hears(now + 11 * MINUTE + 5 * SECOND).await);
    // One that crashes again and again is not: it would be started without end.
    let rig = Rig::new(Running::On);
    rig.report(gone());
    rig.say(now);
    for m in [1, 5, 9] {
        rig.look(now + m * MINUTE, fails.clone()).await;
    }
    for n in 0..20 {
        let up = n % 2 == 0;
        rig.report(if up { vec![idle("a1")] } else { gone() });
        assert!(!rig.hears(now + 10 * MINUTE + n * 30 * SECOND).await);
    }
    // Nor does a look change that its profile takes no messages, and its owner hears that once.
    let rig = Rig::new(Running::On);
    rig.say(now);
    let holds = Takes::No("refused: that profile holds messages for its owner to accept");
    rig.look(now, holds.clone()).await;
    rig.state.settle_flag("a1").unwrap();
    rig.shown(now + SECOND);
    rig.say(now + 5 * MINUTE);
    rig.look(now + 5 * MINUTE, holds).await;
    assert_eq!(rig.flag(), None);
}

#[tokio::test]
async fn news_that_isnt_read_comes_again_and_a_restart_repeats_nothing() {
    let mut rig = Rig::new(Running::On);
    rig.say(NOW);
    assert!(rig.hears(NOW).await);
    assert!(!rig.hears(NOW + MINUTE).await);
    rig.teller = Arc::new(Teller::new(Duration::from_millis(200)));
    assert!(!rig.hears(NOW + 2 * MINUTE).await, "after a restart");
    let mut now = NOW;
    for _ in 0..3 {
        now += 16 * MINUTE;
        assert!(rig.hears(now).await);
    }
    assert!(!rig.hears(now + 16 * MINUTE).await);
    assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
    rig.shown(now + 17 * MINUTE);
    assert!(!rig.hears(now + 18 * MINUTE).await);
    assert_eq!(rig.flag(), None);
}

#[tokio::test]
async fn what_was_told_goes_with_its_list_and_holds_no_words() {
    let rig = Rig::new(Running::On);
    rig.say(NOW);
    rig.request("w1");
    assert!(rig.hears(NOW).await);

    let lists = rig.state.lists.clone().unwrap();
    let rows = |sql: &str| -> i64 { lists.conn().query_row(sql, [], |r| r.get(0)).unwrap() };
    assert_eq!(rows("SELECT COUNT(*) FROM list_news WHERE about = 'M1'"), 1);
    lists.delete(&rig.id).unwrap();
    for table in ["list_news", "list_news_times", "list_desk"] {
        assert_eq!(rows(&format!("SELECT COUNT(*) FROM {table}")), 0, "{table}");
    }
}

#[tokio::test]
async fn views_show_what_a_session_is_for() {
    let rig = Rig::new(Running::On);
    let mut claims = idle("w1");
    claims.job = Some(Job {
        title: "made up".into(),
        ..Default::default()
    });
    rig.report(vec![idle("a1"), claims]);
    let job = || {
        rig.state
            .registry()
            .listed("w1", Instant::now())
            .unwrap()
            .info
            .job
    };
    assert_eq!(job(), None, "not what a machine says");
    rig.request("w1");
    rig.look(NOW, Takes::Yes).await;
    let its = job().unwrap();
    assert_eq!(
        (its.request.as_str(), its.title.as_str()),
        ("R1", "Coupon <twice>")
    );
    assert_eq!(its.list, rig.id);
    assert!(!format!("{its:?}").contains("Coupon"), "it could be logged");
    rig.change(|_, l| l.requests.get_mut(&1).unwrap().title = "Coupon once".into());
    rig.look(NOW, Takes::Yes).await;
    assert_eq!(job().unwrap().title, "Coupon once");
    rig.run(Running::Off);
    rig.look(NOW, Takes::Yes).await;
    assert_eq!(job(), None);
}

#[tokio::test]
async fn a_session_that_leaves_its_job_is_told_once() {
    use crate::fleet::proto::{Automated, PrInfo};
    let works = || SessionInfo {
        activity: Some(Activity {
            kind: ActivityKind::Active,
            ..Default::default()
        }),
        ..session("w1", SessionState::Working, Some(SessionStatus::Busy))
    };
    let pr = |state: &str| PrInfo {
        number: 7,
        url: "https://github.com/acme/shop/pull/7".into(),
        state: state.into(),
        ..Default::default()
    };
    let with = |prs: Vec<PrInfo>, compacted| SessionInfo {
        prs,
        compacted,
        created_at: Some(NOW),
        ..works()
    };
    let tag = || Some(Automated::default());
    for (s, tag, closed, line) in [
        (
            with(vec![pr("open")], 0),
            tag(),
            false,
            Some("which no request links"),
        ),
        (with(vec![pr("merged")], 0), tag(), false, None),
        (
            with(vec![], 2),
            tag(),
            false,
            Some("cut down, at least 2 times by now"),
        ),
        (with(vec![], 0), None, false, Some("tag it automated")),
        (works(), tag(), false, None),
        (works(), tag(), true, Some("is closed, and")),
        (idle("w1"), tag(), true, None),
    ] {
        let rig = Rig::new(Running::On);
        rig.report(vec![idle("a1"), s]);
        rig.state.tag("w1", tag).unwrap();
        rig.request("w1");
        if closed {
            rig.change(|_, l| l.requests.get_mut(&1).unwrap().closed_at = Some(NOW - HOUR));
        }
        assert!(!rig.hears(NOW).await);
        let told = rig.look(NOW + 4 * MINUTE, Takes::Yes).await;
        rig.shown(NOW + 5 * MINUTE);
        assert!(!rig.hears(NOW + 30 * HOUR).await, "once: {line:?}");
        match line {
            Some(line) => assert!(told[0].0.contains(line), "{line}: {told:?}"),
            None => assert!(told.is_empty(), "{told:?}"),
        }
    }
    // Linked, and the owner took the tag off: all is well.
    let rig = Rig::new(Running::On);
    rig.report(vec![idle("a1"), with(vec![pr("open")], 0)]);
    rig.request("w1");
    rig.state.tag_by_owner("w1", false).unwrap();
    rig.change(|_, l| {
        let link = "https://github.com/Acme/shop/pull/7/".into();
        l.requests.get_mut(&1).unwrap().links = vec![link];
    });
    rig.look(NOW, Takes::Yes).await;
    assert!(!rig.hears(NOW + 4 * MINUTE).await);

    // Not again when a month has passed, but each time it is compacted: also where its new transcript
    // counts from one again.
    let rig = Rig::new(Running::On);
    let cut = |at| SessionInfo {
        compacted_at: Some(at),
        ..with(vec![pr("open")], 1)
    };
    rig.report(vec![idle("a1"), cut(NOW)]);
    rig.state.tag("w1", tag()).unwrap();
    rig.request("w1");
    rig.look(NOW, Takes::Yes).await;
    let told = rig.look(NOW + 4 * MINUTE, Takes::Yes).await;
    assert!(told[0].0.contains("cut down"), "{told:?}");
    assert!(told[0].0.contains("pull/7"), "{told:?}");
    rig.shown(NOW + 5 * MINUTE);
    let lists = rig.state.lists.clone().unwrap();
    lists.sweep(NOW + 40 * DAY).unwrap();
    assert!(!rig.hears(NOW + 40 * DAY).await);
    rig.report(vec![idle("a1"), cut(NOW + 40 * DAY)]);
    rig.look(NOW + 40 * DAY, Takes::Yes).await;
    let told = rig.look(NOW + 40 * DAY + 4 * MINUTE, Takes::Yes).await;
    assert!(told[0].0.contains("cut down"), "{told:?}");
    assert!(!told[0].0.contains("pull/7"), "{told:?}");
}

/// That the owner never wrote in a session is only said where it is known, and what they do there after
/// its request closed is their own.
#[tokio::test]
async fn what_the_owner_does_in_a_session_is_not_taken_for_straying() {
    let new = || SessionInfo {
        created_at: Some(NOW),
        activity: Some(Activity {
            kind: ActivityKind::Active,
            ..Default::default()
        }),
        ..session("w1", SessionState::Working, Some(SessionStatus::Busy))
    };
    let older = SessionInfo {
        created_at: Some(NOW - 1),
        ..new()
    };
    let unknown = SessionInfo {
        created_at: None,
        ..new()
    };
    let elsewhere = SessionInfo {
        project: "acme/other".into(),
        ..new()
    };
    let profile = SessionInfo {
        profile: Some("work".into()),
        ..new()
    };
    for (s, closed, wrote, line) in [
        (new(), false, false, Some("tag it automated")),
        (new(), false, true, None),
        (older, false, false, None),
        (unknown, false, false, None),
        (elsewhere, false, false, None),
        (profile, false, false, None),
        (new(), true, false, Some("works on")),
        (new(), true, true, None),
    ] {
        let rig = Rig::new(Running::On);
        rig.change(|h, _| h.made_at = NOW);
        rig.report(vec![idle("a1"), s]);
        rig.request("w1");
        rig.change(|_, l| {
            l.requests.get_mut(&1).unwrap().closed_at = closed.then_some(NOW - HOUR);
            if wrote {
                let m = json!({"text": "x", "at": NOW, "source": "typed", "session": "w1"});
                l.hear(serde_json::from_value(m).unwrap());
            }
        });
        rig.look(NOW, Takes::Yes).await;
        let told = rig.look(NOW + 4 * MINUTE, Takes::Yes).await;
        let all = format!("{told:?}");
        match line {
            Some(line) => assert!(all.contains(line), "{all}"),
            None => assert!(
                !all.contains("automated (") && !all.contains("works on"),
                "{all}"
            ),
        }
    }
}

#[tokio::test]
async fn nothing_is_said_of_a_machine_that_sends_no_words_nor_of_another_session_by_the_same_id() {
    let rig = Rig::new(Running::On);
    rig.change(|h, _| h.made_at = NOW);
    let new = SessionInfo {
        created_at: Some(NOW),
        ..idle("w1")
    };
    let other = SessionInfo {
        other_ids: vec!["w1".into()],
        compacted: 1,
        ..idle("w2")
    };
    let r = MachineReport {
        machine: "m1".into(),
        capabilities: vec![capability::PEERS.into(), capability::PEERS_INBOUND.into()],
        sessions: vec![idle("a1"), new, other],
        ..Default::default()
    };
    rig.state.registry().report("m1", r, Instant::now());
    rig.request("w1");
    for now in [NOW, NOW + 4 * MINUTE] {
        let told = format!("{:?}", rig.look(now, Takes::Yes).await);
        assert!(
            !told.contains("automated (") && !told.contains("cut down"),
            "{told}"
        );
    }
}

#[tokio::test]
async fn an_open_request_on_one_list_goes_before_a_closed_one_on_another() {
    for (first, second) in [("acme/a", "acme/z"), ("acme/z", "acme/a")] {
        let rig = Rig::new(Running::On);
        let lists = rig.state.lists.clone().unwrap();
        for (project, title, closed) in [(first, "open", None), (second, "closed", Some(NOW))] {
            let id = lists.make("claude", project, "Shop", NOW).unwrap().id;
            let r = json!({"title": title, "words": "x", "asked_at": 1, "closed_at": closed,
                "who": [{"id": "w1", "name": "w1"}]});
            let put = |_: &mut Head, l: &mut Whole| {
                l.about.running = Running::On;
                l.requests.insert(1, serde_json::from_value(r).unwrap());
                Ok(())
            };
            lists.change(&id, ("x", "y"), NOW, put).unwrap();
        }
        assert_eq!(lists.jobs().unwrap()["w1"].title, "open");
    }
}
