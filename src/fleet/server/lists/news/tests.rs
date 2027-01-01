use std::path::Path;

use serde_json::json;

use super::*;
use crate::config::ListsCfg;
use crate::fleet::list::By;

use crate::fleet::proto::{
    capability, Activity, Command, CommandResult, MachineLocation, MachineReport, OpenPull,
    PeerEntry, PrInfo, Pulls, PEER_ASLEEP,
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

/// What GitHub says, if it can be asked, and the links it was asked about each time.
type Github = (Option<Pulls>, Vec<Vec<String>>);

/// A list, the machine its assistant `a1` is on, and what that machine was handed.
struct Rig {
    state: Arc<FleetState>,
    teller: Arc<Teller>,
    id: String,
    /// The sessions as `m1` last reported them.
    there: Mutex<Vec<SessionInfo>>,
    /// What GitHub says when `m1` asks it, and which links it was asked about each time.
    github: Arc<Mutex<Github>>,
    /// Whether `m1` says that its profile takes messages, and whether it hands out any.
    messages: Mutex<(Option<bool>, bool)>,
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
            github: Arc::default(),
            messages: Mutex::new((None, true)),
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
        let asks = self.github.lock().unwrap().0.is_some();
        let messages = *self.messages.lock().unwrap();
        report(&self.state, &sessions, asks, messages);
        let lists = self.state.lists.clone().unwrap();
        lists.wanted("m1", &sessions, NOW).unwrap();
        *self.there.lock().unwrap() = sessions;
    }

    /// It looks at `now`: what the assistant was sent, and for each whether it may be started.
    async fn look(&self, now: u64, takes: Takes) -> Vec<(String, bool)> {
        let told: Arc<Mutex<Vec<(String, bool)>>> = Arc::default();
        let (s, out) = (self.state.clone(), told.clone());
        let github = self.github.clone();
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
                    let mut pulls = None;
                    if let Command::Pulls { links, project, .. } = &q.command {
                        assert_eq!(project, "acme/shop");
                        let mut github = github.lock().unwrap();
                        github.1.push(links.clone());
                        pulls = github.0.clone();
                    }
                    let answer = match takes {
                        Takes::No(why) => CommandResult::err(why),
                        _ => CommandResult {
                            ok: true,
                            pulls,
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

    /// From now on `m1` can ask GitHub, which says this.
    fn github_says(&self, pulls: Pulls) {
        self.github.lock().unwrap().0 = Some(pulls);
        let there = self.there.lock().unwrap().clone();
        self.report(there);
    }

    fn profile_takes(&self, messages: Option<bool>) {
        self.messages.lock().unwrap().0 = messages;
        let there = self.there.lock().unwrap().clone();
        self.report(there);
    }

    fn messages(&self, any: bool) {
        self.messages.lock().unwrap().1 = any;
        let there = self.there.lock().unwrap().clone();
        self.report(there);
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

fn report(
    st: &FleetState,
    sessions: &[SessionInfo],
    asks_github: bool,
    (takes_messages, any): (Option<bool>, bool),
) {
    let mut r = MachineReport {
        machine: "m1".into(),
        capabilities: [
            capability::PEERS,
            capability::PEERS_INBOUND,
            capability::OWNER_WORDS,
        ]
        .map(Into::into)
        .to_vec(),
        sessions: sessions.to_vec(),
        // Where the owner works, in UTC: `NOW` is 8 in the morning.
        location: Some(MachineLocation::Local),
        utc_offset: Some(0),
        profiles: vec![ProfileInfo {
            id: "claude".into(),
            takes_messages,
            ..Default::default()
        }],
        ..Default::default()
    };
    if !any {
        r.capabilities.retain(|c| c != capability::PEERS_INBOUND);
    }
    if asks_github {
        r.capabilities.push(capability::PULLS.into());
        // A session `old` stands for an older pooltime there.
        if !sessions.iter().any(|s| s.session_id == "old") {
            r.capabilities.push(capability::LIST_CHECKS.into());
        }
    }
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
        activity: Some(Activity {
            kind: ActivityKind::Scheduled,
            ..Default::default()
        }),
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
    // Nor is anybody on it, with a machine that nobody has heard of for so long.
    let told = rig.look(NOW + 4 * MINUTE, Takes::Yes).await;
    assert!(!told[0].0.contains("is gone"), "{told:?}");
    assert!(told[0].0.contains("no session is on it"), "{told:?}");
}

/// The files of a list before may name any session, also one that this profile is to know nothing of.
#[tokio::test]
async fn a_session_of_another_profile_is_no_news() {
    for (profile, told) in [("claude", true), ("claude-work", false)] {
        let rig = Rig::new(Running::On);
        let w1 = |state| SessionInfo {
            name: "Secret client".into(),
            profile: Some(profile.into()),
            ..session("w1", state, None)
        };
        rig.report(vec![idle("a1"), w1(SessionState::Working)]);
        rig.request("w1");
        rig.report(vec![idle("a1"), w1(SessionState::Done)]);
        let mut all = rig.look(NOW, Takes::Yes).await;
        all.extend(rig.look(NOW + 4 * MINUTE, Takes::Yes).await);
        assert_eq!(format!("{all:?}").contains("Secret"), told, "{all:?}");
    }
}

#[tokio::test]
async fn one_that_doesnt_start_is_tried_again_and_its_owner_told_once() {
    let rig = Rig::new(Running::On);
    rig.report(vec![without_process("a1", SessionState::Failed)]);
    rig.say(NOW);
    let no = Takes::No("that session is asleep and did not start: its folder is gone");
    assert_eq!(rig.look(NOW, no.clone()).await.len(), 1);
    let now = NOW;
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
    let now = NOW;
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

/// An open request that nobody is on, with `next` as its next step.
fn stands(rig: &Rig, next: serde_json::Value) -> u64 {
    let r =
        json!({"title": "Coupon <twice>", "words": "a secret wish", "asked_at": 1, "next": next});
    let mut n = 0;
    rig.change(|_, l| {
        l.last.request += 1;
        n = l.last.request;
        l.requests.insert(n, serde_json::from_value(r).unwrap());
    });
    n
}

fn next_step(rig: &Rig, n: u64, next: serde_json::Value) {
    rig.change(|_, l| {
        l.requests.get_mut(&n).unwrap().next = serde_json::from_value(next).unwrap();
    });
}

/// "Done when" of following up: what is due wakes the assistant, again until it moved, and by day.
#[tokio::test]
async fn a_due_request_wakes_the_assistant_until_it_moved_and_not_at_night() {
    let rig = Rig::new(Running::On);
    // Its process is gone: it is started for it.
    rig.report(vec![without_process("a1", SessionState::Done)]);
    let n = stands(&rig, json!({"what": "count them", "look": NOW + 2 * HOUR}));
    assert!(!rig.hears(NOW + 2 * HOUR - 1).await, "before its time");
    let told = rig.look(NOW + 2 * HOUR, Takes::Yes).await;
    assert_eq!(told.len(), 1);
    let (text, wakes) = &told[0];
    assert!(*wakes);
    assert!(text.contains("it is time to look at it again"), "{text}");
    assert!(text.contains("One that has none of these comes up again"));
    assert!(
        !text.contains("secret") && !text.contains("<twice>"),
        "{text}"
    );
    // It looks, and does nothing: again, however it says it stands.
    rig.shown(NOW + 2 * HOUR + SECOND);
    rig.change(|_, l| l.requests.get_mut(&n).unwrap().line = "soon".into());
    assert!(!rig.hears(NOW + 6 * HOUR - 1).await);
    assert!(rig.hears(NOW + 6 * HOUR).await, "after four hours");
    rig.shown(NOW + 6 * HOUR + SECOND);
    // The third time would be at 22:00, which is night: in the morning.
    for at in [14 * HOUR, 18 * HOUR, 24 * HOUR - 1] {
        assert!(!rig.hears(NOW + at).await, "{at}");
    }
    assert!(rig.hears(NOW + 24 * HOUR).await);
    rig.shown(NOW + 24 * HOUR + SECOND);
    // A new time: quiet until then, also for longer than it would be told again.
    let look = NOW + 60 * HOUR;
    next_step(&rig, n, json!({"what": "count them", "look": look}));
    for at in [28, 32, 48, 59] {
        assert!(!rig.hears(NOW + at * HOUR).await, "{at}");
    }
    assert!(rig.hears(look).await);
    rig.shown(look + SECOND);
    // Closed: over.
    rig.change(|_, l| l.requests.get_mut(&n).unwrap().closed_at = Some(look + MINUTE));
    for at in [4, 24, 48, 96] {
        assert!(!rig.hears(look + at * HOUR).await, "{at}");
    }
}

/// The night is where the owner is, not where the server is; what they say themselves comes at any time.
#[tokio::test]
async fn the_night_goes_by_the_owners_machine() {
    for (offset, night) in [
        (0, false),
        (-3600, true),
        (13 * 3600, false),
        (14 * 3600, true),
    ] {
        let rig = Rig::new(Running::On);
        stands(&rig, json!({"what": "count them", "look": NOW}));
        let laptop = |offset, location| MachineReport {
            machine: "laptop".into(),
            location: Some(location),
            utc_offset: Some(offset),
            ..Default::default()
        };
        let one = |r: MachineReport| {
            let name = r.machine.clone();
            rig.state.registry().report(&name, r, Instant::now());
        };
        let m1 = rig.state.registry().report_of("m1").unwrap().clone();
        // The machine of the assistant is no place where they work.
        one(MachineReport {
            location: Some(MachineLocation::Remote),
            utc_offset: Some(5 * 3600),
            ..m1
        });
        one(laptop(offset, MachineLocation::Local));
        assert_eq!(rig.hears(NOW).await, !night, "{offset}");
        rig.say(NOW);
        rig.shown(NOW);
        rig.say(NOW + SECOND);
        assert!(rig.hears(NOW + SECOND).await, "{offset}: their own words");
    }
}

/// Each open request has somebody on it, a question, or a next step.
#[tokio::test]
async fn a_request_with_nobody_nothing_asked_and_no_next_step_comes_up() {
    let rig = Rig::new(Running::On);
    let n = stands(&rig, json!(null));
    rig.change(|_, l| l.requests.get_mut(&n).unwrap().begun_at = Some(NOW));
    assert!(!rig.hears(NOW).await, "it has an hour for it");
    assert!(!rig.hears(NOW + HOUR).await, "not at the first sight of it");
    let told = rig.look(NOW + HOUR + 3 * MINUTE, Takes::Yes).await;
    assert!(told[0].0.contains("no session is on it"), "{told:?}");
    rig.shown(NOW + HOUR + 4 * MINUTE);
    let q = json!({"text": "Which?", "kind": "look", "at": 1, "request": n});
    rig.change(|_, l| {
        l.questions.insert(1, serde_json::from_value(q).unwrap());
    });
    assert!(!rig.hears(NOW + 10 * HOUR).await, "it is asked");
    // It waits for another one, which is closed long before the time.
    let rig = Rig::new(Running::On);
    let other = stands(&rig, json!({"what": "x", "look": NOW + 90 * HOUR}));
    let after = format!("R{other}");
    stands(
        &rig,
        json!({"what": "then this", "look": NOW + 90 * HOUR, "after": [after]}),
    );
    assert!(!rig.hears(NOW + HOUR).await);
    rig.change(|_, l| l.requests.get_mut(&other).unwrap().closed_at = Some(NOW + 2 * HOUR));
    let told = rig.look(NOW + 2 * HOUR, Takes::Yes).await;
    assert!(told[0].0.contains("what it waited for is over"), "{told:?}");
}

/// The session that ended is told of once, not as a request with nobody on it besides.
#[tokio::test]
async fn a_request_is_not_told_twice_for_one_thing() {
    let rig = Rig::new(Running::On);
    let done = SessionInfo {
        finished_at: Some(NOW),
        ..idle("w1")
    };
    rig.report(vec![idle("a1"), done]);
    rig.request("w1");
    assert!(!rig.hears(NOW).await);
    let told = rig.look(NOW + 2 * MINUTE, Takes::Yes).await;
    assert!(told[0].0.contains("is done"), "{told:?}");
    rig.shown(NOW + 3 * MINUTE);
    assert!(!rig.hears(NOW + 3 * HOUR).await);
    let told = rig.look(NOW + 5 * HOUR, Takes::Yes).await;
    assert!(!told[0].0.contains("no session is on it"), "{told:?}");
}

#[tokio::test]
async fn one_that_its_session_has_beside_others_comes_up_after_a_day() {
    let rig = Rig::new(Running::On);
    rig.report(vec![
        idle("a1"),
        session("w1", SessionState::Working, Some(SessionStatus::Busy)),
    ]);
    rig.request("w1");
    rig.request("w1");
    let noted = |n: u64, at: u64| {
        rig.change(|_, l| l.requests.get_mut(&n).unwrap().line_at = Some(at));
    };
    noted(1, NOW);
    noted(2, NOW + 5 * HOUR);
    assert!(!rig.hears(NOW + 24 * HOUR - 1).await);
    let told = rig.look(NOW + 24 * HOUR, Takes::Yes).await;
    assert!(told[0].0.contains("R1 "), "{told:?}");
    assert!(!told[0].0.contains("R2 "), "{told:?}");
    rig.shown(NOW + 24 * HOUR + SECOND);
    noted(1, NOW + 25 * HOUR);
    rig.change(|_, l| l.requests.get_mut(&2).unwrap().closed_at = Some(NOW));
    assert!(
        !rig.hears(NOW + 58 * HOUR).await,
        "it has only that one now"
    );
}

/// A routine whose request was closed as "runs every morning" stopped, and nobody noticed.
#[tokio::test]
async fn a_schedule_that_did_not_run_is_news_also_of_a_closed_request() {
    let at = |runs_at, status| SessionInfo {
        scheduled: Some(true),
        runs_at,
        ..session("w1", SessionState::Done, status)
    };
    let ran = NOW + 24 * HOUR;
    let dialog = SessionInfo {
        dialog: Some("d1".into()),
        ..at(Some(ran), Some(SessionStatus::Waiting))
    };
    let stopped = SessionInfo {
        state: SessionState::Stopped,
        ..at(Some(ran), None)
    };
    // Its last run ended with a question, which nobody is told of a closed request.
    let asks = SessionInfo {
        state: SessionState::Blocked,
        needs: Some("Shall I go on?".into()),
        ..at(Some(ran), None)
    };
    for (s, now, line) in [
        (at(Some(ran), None), ran + 49 * MINUTE, None),
        (
            at(Some(ran), None),
            ran + HOUR,
            Some("its process has ended"),
        ),
        (
            at(Some(ran), Some(SessionStatus::Idle)),
            ran + HOUR,
            Some("ran out"),
        ),
        (at(None, None), ran + HOUR, None),
        (dialog, ran + HOUR, None),
        (stopped, ran + HOUR, None),
        (asks, ran + HOUR, Some("its process has ended")),
    ] {
        let rig = Rig::new(Running::On);
        rig.report(vec![idle("a1"), s]);
        rig.request("w1");
        rig.change(|_, l| l.requests.get_mut(&1).unwrap().closed_at = Some(NOW));
        assert!(!rig.hears(now).await, "a machine may only just be back");
        let now = now + 10 * MINUTE;
        let told = rig.look(now, Takes::Yes).await;
        match line {
            None => assert!(told.is_empty(), "{told:?}"),
            Some(line) => {
                assert!(told[0].0.contains("was to run on its schedule an hour ago"));
                assert!(told[0].0.contains(line), "{told:?}");
                rig.shown(now + SECOND);
                // It ran again.
                rig.report(vec![idle("a1"), at(Some(now + 90 * HOUR), None)]);
                assert!(!rig.hears(now + 10 * HOUR).await);
            }
        }
    }
}

fn pull(number: u64, moved_at: u64) -> OpenPull {
    OpenPull {
        number,
        moved_at,
        branch: Some(format!("b{number}")),
        ..Default::default()
    }
}

/// GitHub is asked once an hour with one call; what stands still is told once, and again after four days.
#[tokio::test]
async fn a_pull_request_that_stands_still_is_told_and_github_asked_seldom() {
    let rig = Rig::new(Running::On);
    let says = |open: Vec<OpenPull>| {
        rig.github_says(Pulls {
            open,
            all: true,
            ..Default::default()
        })
    };
    let asked = || rig.github.lock().unwrap().1.len();
    let release = OpenPull {
        branch: Some("release-please--main".into()),
        ..pull(9, NOW - 9 * DAY)
    };
    says(vec![
        pull(7, NOW - 2 * DAY),
        pull(8, NOW - DAY + HOUR),
        release,
    ]);
    assert!(!rig.hears(NOW).await, "it is asked first");
    let told = rig.look(NOW + MINUTE, Takes::Yes).await;
    let text = &told[0].0;
    assert!(text.contains("https://github.com/acme/shop/pull/7: nothing was done on it for 2 days"));
    assert!(
        !text.contains("pull/8") && !text.contains("pull/9"),
        "{text}"
    );
    assert!(text.contains("list_leave"));
    rig.shown(NOW + 2 * MINUTE);
    for minute in 2..59 {
        assert!(!rig.hears(NOW + minute * MINUTE).await);
    }
    assert_eq!(asked(), 1);
    // Another server on the same database knows when that was.
    let known = pulls_known(&rig, NOW + 59 * MINUTE);
    let lists = rig.state.lists.clone().unwrap();
    let (head, l) = lists.read(&rig.id).unwrap();
    assert!(!pulls::is_time(
        &rig.state,
        &head,
        &known,
        &l,
        NOW + 59 * MINUTE
    ));
    // 8 is a day old by now.
    rig.hears(NOW + HOUR).await;
    assert_eq!(asked(), 2);
    let told = rig.look(NOW + HOUR + MINUTE, Takes::Yes).await;
    assert!(told.is_empty() || !told[0].0.contains("pull/7"), "{told:?}");
    says(vec![pull(7, NOW - 2 * DAY)]);
    let mut heard = Vec::new();
    for hour in 2..=100 {
        let at = NOW + hour * HOUR;
        for at in [at, at + MINUTE] {
            for (text, _) in rig.look(at, Takes::Yes).await {
                heard.extend(text.contains("pull/7").then_some(hour));
            }
            rig.shown(at + SECOND);
        }
    }
    assert_eq!(heard, [96]);
    // Somebody did something on it: quiet for a day.
    says(vec![pull(7, NOW + 101 * HOUR)]);
    rig.look(NOW + 101 * HOUR, Takes::Yes).await;
    assert!(!rig.hears(NOW + 101 * HOUR + MINUTE).await);
}

fn pulls_known(rig: &Rig, now: u64) -> pulls::Known {
    let lists = rig.state.lists.clone().unwrap();
    let mut conn = lists.conn();
    let tx = conn.transaction().unwrap();
    pulls::known(&tx, &rig.id, now).unwrap()
}

/// Quiet: a session is on it, a request links it, the owner is asked about it, or it is left on purpose.
#[tokio::test]
async fn a_pull_request_that_somebody_has_is_no_news() {
    let url = "https://github.com/acme/shop/pull/7";
    let at = |number: u64| PrInfo {
        number,
        url: format!("https://github.com/acme/shop/pull/{number}"),
        state: "open".into(),
        ..Default::default()
    };
    let works = |prs: Vec<PrInfo>| SessionInfo {
        prs,
        ..session("w1", SessionState::Working, Some(SessionStatus::Busy))
    };
    let sleeps = |prs| SessionInfo { prs, ..idle("w1") };
    let on_branch = SessionInfo {
        worktree_branch: Some("b7".into()),
        ..works(vec![])
    };
    let unknown = |number: u64| PrInfo {
        state: String::new(),
        ..at(number)
    };
    let nothing = |_: &mut Whole| {};
    let linked = |l: &mut Whole| {
        let next = json!({"what": "x", "look": NOW + 9 * DAY});
        let r = json!({"title": "x", "words": "x", "asked_at": 1, "links": [url], "next": next});
        l.requests.insert(5, serde_json::from_value(r).unwrap());
    };
    let asked = |l: &mut Whole| {
        let q = json!({"text": "Merge #7?", "kind": "merge", "at": 1});
        l.questions.insert(5, serde_json::from_value(q).unwrap());
    };
    let left = |l: &mut Whole| {
        l.leave("acme/shop", "#7", "waits for the spring", NOW - DAY)
            .unwrap();
    };
    type Has<'a> = &'a dyn Fn(&mut Whole);
    let cases: [(&str, SessionInfo, Has, bool); 10] = [
        ("nobody", idle("w1"), &nothing, true),
        ("at it", works(vec![at(7), at(3)]), &nothing, false),
        ("on its branch", on_branch, &nothing, false),
        (
            "at it, as far as known",
            works(vec![unknown(3), unknown(7)]),
            &nothing,
            false,
        ),
        (
            "at another one now",
            works(vec![at(3), at(7)]),
            &nothing,
            true,
        ),
        ("asleep", sleeps(vec![at(7)]), &nothing, true),
        ("linked", idle("w1"), &linked, false),
        ("asked", idle("w1"), &asked, false),
        ("left", idle("w1"), &left, false),
        (
            "left, and moved since",
            idle("w1"),
            &|l| {
                l.leave("acme/shop", "#7", "waits", NOW - 9 * DAY).unwrap();
            },
            true,
        ),
    ];
    for (why, s, change, news) in cases {
        let rig = Rig::new(Running::On);
        rig.report(vec![idle("a1"), s]);
        rig.change(|_, l| change(l));
        rig.github_says(Pulls {
            open: vec![pull(7, NOW - 2 * DAY)],
            all: true,
            ..Default::default()
        });
        assert!(!rig.hears(NOW).await, "{why}");
        let told = rig.look(NOW + MINUTE, Takes::Yes).await;
        let named = told.iter().any(|(t, _)| t.contains("pull/7"));
        assert_eq!(named, news, "{why}: {told:?}");
    }
}

/// What was left goes once it moved, also where there are too many for one answer, and never fills up.
#[tokio::test]
async fn what_was_left_is_forgotten_once_it_moved() {
    let rig = Rig::new(Running::On);
    rig.report(vec![idle("a1")]);
    rig.change(|_, l| {
        for n in 1..=101 {
            let at = NOW - 9 * DAY + n;
            l.leave("acme/shop", &n.to_string(), "waits", at).unwrap();
        }
        assert_eq!(l.about.leaves.len(), 100);
        assert!(!l.about.leaves.contains_key("#1"));
    });
    let left = |all: bool, now: u64| {
        let said = Pulls {
            open: vec![pull(7, NOW - DAY), pull(8, NOW - 20 * DAY)],
            all,
            ..Default::default()
        };
        let lists = rig.state.lists.clone().unwrap();
        lists.see_over(&rig.id, &[], Some(&said), now).unwrap();
        let mut left = Vec::new();
        rig.change(|_, l| left = l.about.leaves.keys().cloned().collect());
        left
    };
    let some = left(false, NOW);
    assert_eq!(some.len(), 99);
    assert!(!some.contains(&"#7".to_owned()));
    assert_eq!(left(true, NOW), ["#8"]);
}

/// A request that waits for a merge or a release comes up when that is there.
#[tokio::test]
async fn what_a_request_waits_for_on_github_brings_it_up() {
    let link = "https://github.com/acme/other/pull/3";
    let waits =
        |after: &str| json!({"what": "x", "look": NOW + 9 * DAY, "after": [after], "said_at": NOW});
    let over = |over: Vec<String>, released_at| Pulls {
        over,
        released_at,
        all: true,
        ..Default::default()
    };
    for (after, first, then) in [
        (link, over(vec![], None), over(vec![link.into()], None)),
        (
            "release",
            over(vec![], Some(NOW - 1)),
            over(vec![], Some(NOW + 1)),
        ),
    ] {
        let rig = Rig::new(Running::On);
        stands(&rig, waits(after));
        rig.github_says(first);
        assert!(!rig.hears(NOW).await);
        assert!(!rig.hears(NOW + MINUTE).await, "{after}");
        rig.github_says(then);
        assert!(
            !rig.hears(NOW + HOUR).await,
            "it hears of it with the next look"
        );
        let told = rig.look(NOW + HOUR + MINUTE, Takes::Yes).await;
        assert!(told[0].0.contains("what it waited for is over"), "{after}");
        let links = rig.github.lock().unwrap().1[0].clone();
        assert_eq!(links.len(), usize::from(after == link), "{links:?}");
    }
    // A session's own pull request is known without asking.
    let rig = Rig::new(Running::On);
    stands(&rig, waits(link));
    let merged = PrInfo {
        url: link.into(),
        state: "merged".into(),
        ..Default::default()
    };
    let done = SessionInfo {
        prs: vec![merged],
        ..idle("w1")
    };
    rig.report(vec![idle("a1"), done]);
    rig.hears(NOW).await;
    assert!(rig.hears(NOW + MINUTE).await);
}

/// A stage passes by what GitHub says, which is asked sooner while one waits for it.
#[tokio::test]
async fn a_stage_passes_by_what_github_says() {
    let url = "https://github.com/acme/shop/pull/7";
    let says = |state: &str| Pulls {
        links: Some(serde_json::from_value(json!({url: {"pull": true, "state": state}})).unwrap()),
        all: true,
        ..Default::default()
    };
    let rig = Rig::new(Running::On);
    rig.request("w1");
    rig.change(|_, l| {
        let stage = json!([{"name": "merged", "group": "done", "check": "pr-merged"}]);
        l.about.stages = serde_json::from_value(stage).unwrap();
        l.requests.get_mut(&1).unwrap().links = vec![url.into()];
    });
    let request = || {
        let lists = rig.state.lists.clone().unwrap();
        lists.read(&rig.id).unwrap().1.requests[&1].clone()
    };
    let why = || request().waiting.get("merged").map(|w| w.why.clone());
    // Nobody can be asked: it says so. `m1` has a session of the project.
    rig.hears(NOW).await;
    let old = "the pooltime on m1 is too old to run checks: update it";
    assert_eq!(why().as_deref(), Some(old));
    rig.github_says(says("open"));
    rig.hears(NOW).await;
    assert_eq!(why().as_deref(), Some("#7 open"));
    rig.github_says(says("merged"));
    rig.hears(NOW + 9 * MINUTE).await;
    assert!(request().passed.is_empty(), "not asked again yet");
    rig.run(Running::Paused);
    rig.hears(NOW + 10 * MINUTE).await;
    assert_eq!(rig.github.lock().unwrap().1.len(), 1, "paused");
    rig.run(Running::On);
    rig.hears(NOW + 10 * MINUTE).await;
    let passed = request().passed["merged"].clone();
    assert_eq!((passed.by, passed.proof.as_str()), (By::Check, "#7 merged"));
    assert!(request().waiting.is_empty());
    // An answer that comes once the list is paused changes nothing.
    rig.run(Running::Paused);
    let lists = rig.state.lists.clone().unwrap();
    let now = NOW + 11 * MINUTE;
    lists
        .see_over(&rig.id, &[], Some(&says("open")), now)
        .unwrap();
    assert!(request().passed.contains_key("merged"));
    rig.run(Running::On);
    // Nothing waits any more: once an hour does.
    rig.hears(NOW + 30 * MINUTE).await;
    let asked = rig.github.lock().unwrap().1.clone();
    assert_eq!(asked, vec![vec![url.to_owned()]; 2]);
}

/// One whose machines were asked before by an older pooltime says so too, and isn't asked in vain.
#[tokio::test]
async fn an_older_pooltime_that_answers_is_named_and_asked_hourly() {
    let rig = Rig::new(Running::On);
    rig.report(vec![idle("a1"), idle("old")]);
    rig.github_says(Pulls {
        all: true,
        ..Default::default()
    });
    rig.hears(NOW).await;
    rig.request("w1");
    rig.change(|_, l| {
        let stage = json!([{"name": "merged", "group": "done", "check": "pr-merged"}]);
        l.about.stages = serde_json::from_value(stage).unwrap();
        l.requests.get_mut(&1).unwrap().links = vec!["https://github.com/acme/shop/pull/7".into()];
    });
    for minute in [10, 30, 60, 61, 90] {
        rig.hears(NOW + minute * MINUTE).await;
    }
    assert_eq!(rig.github.lock().unwrap().1.len(), 2);
    let lists = rig.state.lists.clone().unwrap();
    let r = lists.read(&rig.id).unwrap().1.requests[&1].clone();
    assert!(r.waiting["merged"].why.contains("too old"));
    // Once it is updated it is asked soon.
    rig.report(vec![idle("a1")]);
    rig.hears(NOW + 91 * MINUTE).await;
    assert_eq!(rig.github.lock().unwrap().1.len(), 3);
}

/// A server that restarts all the time tells as often as one that never does.
#[tokio::test]
async fn a_restart_neither_loses_nor_repeats_what_is_due() {
    let mut all = Vec::new();
    for restarts in [false, true] {
        let mut rig = Rig::new(Running::On);
        rig.report(vec![
            idle("a1"),
            session("w1", SessionState::Working, Some(SessionStatus::Busy)),
        ]);
        let nobody = stands(&rig, json!(null));
        rig.request("w1");
        rig.change(|_, l| {
            // Theirs in the middle: with nothing after it, their page would ask by itself.
            let stages =
                json!([{"name": "your look", "group": "yours"}, {"name": "out", "group": "done"}]);
            l.about.stages = serde_json::from_value(stages).unwrap();
            let r = l.requests.get_mut(&nobody).unwrap();
            let passed = json!({"by": "owner", "proof": "x", "at": NOW});
            let passed = json!({"your look": passed, "out": passed});
            r.passed = serde_json::from_value(passed).unwrap();
            l.requests.get_mut(&2).unwrap().asked_at = NOW;
        });
        let mut told = Vec::new();
        for hour in 0..100 {
            if restarts {
                rig.teller = Arc::new(Teller::new(Duration::from_millis(1500)));
            }
            for (text, _) in rig.look(NOW + hour * HOUR, Takes::Yes).await {
                told.push((hour, text.contains("R1 "), text.contains("R2 ")));
            }
            rig.shown(NOW + hour * HOUR + SECOND);
            // Its line is said anew: that alone moves nothing.
            rig.change(|_, l| {
                l.requests.get_mut(&nobody).unwrap().line_at = Some(NOW + hour * HOUR + MINUTE);
            });
        }
        assert_eq!(told[0], (1, true, false), "{told:?}");
        assert!(
            told.iter().any(|(at, _, yours)| *yours && *at == 24),
            "{told:?}"
        );
        assert!(told.iter().filter(|(_, first, _)| *first).count() < 8);
        all.push(told);
    }
    assert_eq!(all[0], all[1]);
}

/// A session asleep until its schedule is on its request; one with a wake-up long over is not, nor one that
/// named weeks ago what it waits for.
#[tokio::test]
async fn a_session_that_ended_is_on_its_request_only_for_what_is_to_come() {
    let ended = |runs_at, waits: bool| SessionInfo {
        scheduled: Some(true),
        runs_at,
        finished_at: Some(NOW),
        automated: waits.then(|| crate::fleet::proto::Automated {
            waiting_on: Some("chat".into()),
            ..Default::default()
        }),
        ..without_process("w1", SessionState::Done)
    };
    for (s, on_until) in [
        (ended(Some(NOW + 20 * HOUR), false), 20),
        (ended(None, true), 7 * 24),
        (ended(None, false), 0),
    ] {
        let rig = Rig::new(Running::On);
        let tag = s.automated.clone();
        rig.report(vec![idle("a1"), s]);
        rig.state.tag("w1", tag).unwrap();
        rig.request("w1");
        let mut first = None;
        for hour in 0..200 {
            let now = NOW + hour * HOUR;
            for now in [now, now + 11 * MINUTE] {
                if first.is_none() && rig.hears(now).await {
                    first = Some(hour);
                }
            }
        }
        // By day.
        let first = first.unwrap();
        assert!(
            (on_until..on_until + 12).contains(&first),
            "{on_until}: {first}"
        );
    }
}

/// A time that the assistant sets comes when it said, however often it does so.
#[tokio::test]
async fn a_short_look_is_on_time_each_time() {
    let rig = Rig::new(Running::On);
    let n = stands(&rig, json!({"what": "x", "look": NOW + HOUR}));
    for hour in 1..14 {
        let at = NOW + hour * HOUR;
        assert!(!rig.hears(at - MINUTE).await, "{hour}");
        assert!(rig.hears(at).await, "{hour}");
        rig.shown(at + SECOND);
        next_step(&rig, n, json!({"what": "x", "look": at + HOUR}));
    }
}

#[tokio::test]
async fn an_announced_decision_comes_up_once_its_day_is_over() {
    let rig = Rig::new(Running::On);
    let at = NOW + 2 * HOUR;
    let d = json!({"what": "a secret", "why": "b", "areas": {}, "at": NOW, "not_before": at});
    rig.change(|_, l| {
        l.decisions.insert(4, serde_json::from_value(d).unwrap());
    });
    assert!(!rig.hears(at - 1).await);
    let told = rig.look(at, Takes::Yes).await;
    assert!(
        told[0].0.contains("D4: the day for your user's no"),
        "{told:?}"
    );
    assert!(!told[0].0.contains("secret"));
    rig.shown(at + SECOND);
    rig.change(|_, l| l.decisions.get_mut(&4).unwrap().gone_at = Some(at));
    assert!(!rig.hears(at + 5 * HOUR).await);
}

/// What looks like somebody on a request, and is nobody; and what is somebody, though it looks like nobody.
#[tokio::test]
async fn a_request_does_not_stand_still_for_ever_behind_a_session_that_does_nothing() {
    let quiet = Some(Activity {
        kind: ActivityKind::Idle,
        since: Some(NOW),
        ..Default::default()
    });
    let wake_long_over = SessionInfo {
        scheduled: Some(true),
        activity: quiet.clone(),
        ..session("w1", SessionState::Working, Some(SessionStatus::Idle))
    };
    let done_and_wake_long_over = SessionInfo {
        scheduled: Some(true),
        finished_at: Some(NOW),
        ..idle("w1")
    };
    let waits_for_good = SessionInfo {
        activity: quiet,
        automated: Some(crate::fleet::proto::Automated {
            waiting_on: Some("chat".into()),
            ..Default::default()
        }),
        ..without_process("w1", SessionState::Working)
    };
    let lost_at_dialog = SessionInfo {
        dialog: Some("d1".into()),
        dialog_ended: true,
        needs: Some("answer: Which one?".into()),
        ..without_process("w1", SessionState::Blocked)
    };
    let routine_lost_at_dialog = SessionInfo {
        runs_at: Some(NOW),
        ..lost_at_dialog.clone()
    };
    let moves = SessionInfo {
        moving: serde_json::from_value(json!({"move_id": "m1", "to": "m2", "from": "m1",
            "step": "running", "started_at": ""}))
        .ok(),
        finished_at: Some(NOW),
        ..idle("w1")
    };
    for (why, s, told) in [
        ("a wake-up long over", wake_long_over, true),
        ("done, a wake-up long over", done_and_wake_long_over, true),
        ("waits for good", waits_for_good, true),
        ("its process ended at a dialog", lost_at_dialog, true),
        ("a routine lost at a dialog", routine_lost_at_dialog, true),
        ("it moves", moves, false),
    ] {
        let rig = Rig::new(Running::On);
        let tag = s.automated.clone().unwrap_or_default();
        rig.report(vec![idle("a1"), s]);
        rig.state.tag("w1", Some(tag)).unwrap();
        rig.request("w1");
        let mut heard = false;
        for hour in 0..200 {
            for minute in [0, 4] {
                heard |= rig.hears(NOW + hour * HOUR + minute * MINUTE).await;
            }
        }
        assert_eq!(heard, told, "{why}");
    }
}

/// News that the assistant was told again and again and never looked at: its owner hears of it.
async fn unread(rig: &Rig, from: u64) -> u64 {
    let mut now = from;
    rig.say(now);
    assert!(rig.hears(now).await);
    for _ in 0..3 {
        now += 16 * MINUTE;
        assert!(rig.hears(now).await);
    }
    // It has its time to read the last one too.
    rig.look(now + 14 * MINUTE, Takes::Yes).await;
    assert_eq!(rig.flag(), None);
    now + 15 * MINUTE
}

/// The owner saw "it doesn't react" for hours on one that answered and worked all along.
#[tokio::test]
async fn one_that_calls_its_tools_reacts_though_it_never_looks_at_the_whole_list() {
    let rig = Rig::new(Running::On);
    let lists = rig.state.lists.clone().unwrap();
    // It calls one in between: nobody is told that it doesn't react.
    let mut now = NOW;
    rig.say(now);
    assert!(rig.hears(now).await);
    for _ in 0..8 {
        now += HOUR + MINUTE;
        lists.acted(&rig.id, now).unwrap();
        assert!(rig.hears(now).await, "it is told again all the same");
        rig.hears(now + 5 * SECOND).await;
        assert_eq!(rig.flag(), None);
    }
    // One that did nothing is told of, and its next call takes that back at once.
    for at_dialog in [false, true] {
        let rig = Rig::new(Running::On);
        let lists = rig.state.lists.clone().unwrap();
        let now = unread(&rig, NOW).await;
        rig.look(now + 5 * SECOND, Takes::Yes).await;
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
        // A turn alone is no sign: each piece of news starts one.
        let busy = session("a1", SessionState::Working, Some(SessionStatus::Busy));
        rig.report(vec![busy]);
        rig.look(now + MINUTE, Takes::Yes).await;
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
        if at_dialog {
            rig.report(vec![SessionInfo {
                dialog: Some("d1".into()),
                ..idle("a1")
            }]);
        }
        lists.acted(&rig.id, now).unwrap();
        rig.look(now + 2 * MINUTE + 5 * SECOND, Takes::Yes).await;
        assert_eq!(rig.flag(), None, "at a dialog: {at_dialog}");
        // It falls silent again.
        rig.report(vec![idle("a1")]);
        for h in 1..=5 {
            rig.look(now + h * (HOUR + MINUTE), Takes::Yes).await;
        }
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
    }
}

/// Each flag goes at the next look once its own reason is over, whatever else is open.
#[tokio::test]
async fn a_flag_goes_with_its_own_reason() {
    // Stopped, with news from before that it never looked at; then its owner starts it, and it asks.
    for asks in [false, true] {
        let rig = Rig::new(Running::On);
        rig.say(NOW);
        assert!(rig.hears(NOW).await);
        rig.report(vec![without_process("a1", SessionState::Stopped)]);
        rig.look(NOW + HOUR, Takes::Yes).await;
        rig.look(NOW + HOUR + 11 * MINUTE, Takes::Yes).await;
        assert_eq!(rig.flag().as_deref(), Some(START_IT));
        rig.report(vec![SessionInfo {
            dialog: asks.then(|| "d1".into()),
            ..idle("a1")
        }]);
        rig.look(NOW + HOUR + 12 * MINUTE, Takes::Never).await;
        assert_eq!(rig.flag(), None, "started, at a dialog: {asks}");
    }

    // It didn't start, and now it is up: for a minute, not just between two crashes.
    let now = NOW;
    let fails = Takes::No("that session is asleep and did not start: x");
    for dialog in [false, true] {
        let rig = Rig::new(Running::On);
        rig.report(vec![without_process("a1", SessionState::Failed)]);
        rig.say(now);
        for m in [1, 5, 9] {
            rig.look(now + m * MINUTE, fails.clone()).await;
        }
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
        let mut up = session("a1", SessionState::Working, Some(SessionStatus::Busy));
        up.dialog = dialog.then(|| "d1".into());
        rig.report(vec![up]);
        rig.look(now + 10 * MINUTE, Takes::Never).await;
        rig.look(now + 10 * MINUTE + 55 * SECOND, Takes::Never)
            .await;
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
        rig.look(now + 11 * MINUTE, Takes::Never).await;
        rig.look(now + 11 * MINUTE + 5 * SECOND, Takes::Never).await;
        assert_eq!(rig.flag(), None, "at a dialog: {dialog}");
    }

    // Its profile held messages, and its owner changed that. Nothing says so on an older machine: there
    // it goes with the news.
    let holds = Takes::No("refused: that profile holds messages for its owner to accept");
    for (says, goes) in [(Some(true), true), (Some(false), false), (None, false)] {
        let rig = Rig::new(Running::On);
        rig.say(now);
        rig.look(now, holds.clone()).await;
        assert_eq!(rig.flag().as_deref(), Some(HOLDS));
        rig.profile_takes(says);
        rig.look(now + 10 * SECOND, Takes::Never).await;
        assert_eq!(rig.flag().is_none(), goes, "{says:?}");
        if goes {
            assert!(rig.hears(now + 15 * SECOND).await, "and the news at once");
        }
    }

    // Its machine took none, and does now (or it was moved).
    let rig = Rig::new(Running::On);
    rig.say(now);
    rig.messages(false);
    rig.look(now, Takes::Yes).await;
    assert_eq!(rig.flag().as_deref(), Some(ELSEWHERE));
    rig.look(now + 10 * SECOND, Takes::Yes).await;
    assert_eq!(rig.flag().as_deref(), Some(ELSEWHERE));
    rig.messages(true);
    rig.look(now + 20 * SECOND, Takes::Never).await;
    assert_eq!(rig.flag(), None);
    assert!(rig.hears(now + 25 * SECOND).await, "and the news at once");
}

/// It is no assistant any more: nothing of what pooltime said of it stands.
#[tokio::test]
async fn a_flag_goes_with_its_assistant() {
    for deleted in [true, false] {
        let rig = Rig::new(Running::On);
        let now = unread(&rig, NOW).await;
        rig.look(now + 5 * SECOND, Takes::Yes).await;
        assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
        let lists = rig.state.lists.clone().unwrap();
        match deleted {
            true => lists.delete(&rig.id).unwrap(),
            false => rig.change(|_, l| l.about.assistant = Some("a2".into())),
        }
        rig.look(now + 10 * SECOND, Takes::Yes).await;
        assert_eq!(rig.flag(), None, "deleted: {deleted}");
    }
    // What a session asks for itself is its own.
    let rig = Rig::new(Running::On);
    rig.state.raise_flag("other", "Plug it in", false).unwrap();
    rig.report(vec![idle("a1"), idle("other")]);
    rig.look(NOW, Takes::Yes).await;
    let other = rig.state.registry().listed("other", Instant::now());
    assert!(other.unwrap().info.needs_you.is_some());
}

/// A server from before kept no count of it: what it had told stays told, and the flag goes.
#[test]
fn the_tables_of_an_earlier_server_are_taken_over() {
    let dir = tempfile::tempdir().unwrap();
    let db = dir.path().join("fleet.db");
    let conn = rusqlite::Connection::open(&db).unwrap();
    let before = TABLES.replace(",\n        silent INTEGER NOT NULL DEFAULT 0", "");
    assert!(!before.contains("silent"));
    conn.execute_batch(&before).unwrap();
    let sql = "INSERT INTO list_desk (list, told_at, unread, flag) VALUES ('l1', 7, 4, ?1)";
    conn.execute(sql, [DOESNT_READ]).unwrap();
    for _ in 0..2 {
        let lists = ListStore::open(&db, ListsCfg::default()).unwrap();
        let mut conn = lists.conn();
        let (desk, flag) = desk_of(&conn.transaction().unwrap(), "l1", NOW).unwrap();
        assert_eq!((desk.told_at, desk.unread, desk.silent), (7, 4, 0));
        assert_eq!(flag.as_deref(), Some(DOESNT_READ));
    }
}

/// Each time a flag comes up, its owner's phone buzzes: what goes on is told of once.
#[tokio::test]
async fn what_stays_wrong_is_flagged_once() {
    let fails = || Takes::No("refused: that profile is not served with peers on here");
    let busy = || session("a1", SessionState::Working, Some(SessionStatus::Busy));
    let gone = || without_process("a1", SessionState::Failed);
    // What it is at, by the seconds since it began.
    type At = Box<dyn Fn(u64) -> SessionInfo>;
    let cases: [(&str, At, bool); 4] = [
        (
            "at work, and its machine refuses",
            Box::new(move |_| busy()),
            false,
        ),
        (
            "crashes each time",
            Box::new(move |s| if s % 300 < 15 { busy() } else { gone() }),
            false,
        ),
        ("idle, and calls its tools", Box::new(|_| idle("a1")), true),
        ("never starts", Box::new(move |_| gone()), false),
    ];
    for (what, at, calls) in cases {
        let rig = Rig::new(Running::On);
        let lists = rig.state.lists.clone().unwrap();
        rig.say(NOW);
        let (mut raised, mut tries, mut was) = (0, 0, None);
        for s in (0..3600).step_by(15) {
            let now = NOW + s * SECOND;
            rig.report(vec![at(s)]);
            if calls && s % 600 == 0 {
                lists.acted(&rig.id, now).unwrap();
            }
            tries += rig.look(now, fails()).await.len();
            let flag = rig.flag();
            raised += usize::from(flag.is_some() && was.is_none());
            was = flag;
        }
        assert_eq!((raised, was.as_deref()), (1, Some(DOESNT_START)), "{what}");
        // Three, then seldom; one that does something is tried a little more often.
        assert_eq!(tries, if calls { 5 } else { 3 }, "{what}");
    }
}

/// Refused for its profile, though that takes messages as far as its machine last said: it is asked once
/// more before its owner is told what is not so.
#[tokio::test]
async fn a_profile_that_takes_messages_is_not_said_to_hold_them() {
    let holds = Takes::No("refused: that profile holds messages for its owner to accept");
    let rig = Rig::new(Running::On);
    rig.profile_takes(Some(true));
    rig.say(NOW);
    assert_eq!(rig.look(NOW, holds.clone()).await.len(), 1);
    assert_eq!(rig.flag(), None);
    rig.profile_takes(Some(false));
    assert_eq!(rig.look(NOW + 4 * MINUTE, holds).await.len(), 1);
    assert_eq!(rig.flag().as_deref(), Some(HOLDS));
}

/// What the one before it did is not its doing.
#[tokio::test]
async fn another_assistant_begins_anew() {
    let to = |rig: &Rig| {
        rig.report(vec![idle("a1"), idle("a2")]);
        rig.change(|_, l| l.about.assistant = Some("a2".into()));
    };
    let of_a2 = |rig: &Rig| {
        let s = rig.state.registry().listed("a2", Instant::now()).unwrap();
        s.info.needs_you.map(|f| f.what)
    };
    for flagged in [true, false] {
        let rig = Rig::new(Running::On);
        let mut now = unread(&rig, NOW).await;
        if flagged {
            rig.look(now, Takes::Yes).await;
            assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
        }
        to(&rig);
        // It has as long as any other, and is flagged if it ignores its news too.
        for n in 0..4 {
            assert_eq!(of_a2(&rig), None, "{n}");
            now += HOUR + MINUTE;
            assert!(rig.hears(now).await, "{n}");
        }
        rig.look(now + 15 * MINUTE, Takes::Yes).await;
        assert_eq!(of_a2(&rig).as_deref(), Some(DOESNT_READ), "{flagged}");
        assert_eq!(rig.flag(), None, "the one before");
    }
}

/// A session that isn't there for a moment, or a list that this build can't read, takes no flag away.
#[tokio::test]
async fn a_flag_stays_where_nobody_knows_whose_it_is() {
    let flag_of = |rig: &Rig, id: &str| {
        let s = rig.state.registry().listed(id, Instant::now())?;
        s.info.needs_you.map(|f| f.what)
    };
    for (unreadable, id) in [(false, "a1-now"), (true, "a1")] {
        let rig = Rig::new(Running::On);
        let its = || SessionInfo {
            session_id: id.into(),
            other_ids: vec!["a1".into()],
            ..idle("a1")
        };
        rig.report(vec![its()]);
        let now = unread(&rig, NOW).await;
        rig.look(now, Takes::Yes).await;
        assert_eq!(flag_of(&rig, id).as_deref(), Some(DOESNT_READ));
        let lists = rig.state.lists.clone().unwrap();
        let about: String = {
            let conn = lists.conn();
            let sql = "SELECT about FROM lists";
            conn.query_row(sql, [], |r| r.get(0)).unwrap()
        };
        let put = |about: &str| {
            let conn = lists.conn();
            conn.execute("UPDATE lists SET about = ?1", [about])
                .unwrap();
        };
        match unreadable {
            true => put("{"),
            false => rig.report(vec![]),
        }
        rig.look(now + 5 * SECOND, Takes::Yes).await;
        put(&about);
        rig.report(vec![its()]);
        rig.look(now + 10 * SECOND, Takes::Yes).await;
        let still = flag_of(&rig, id);
        assert_eq!(still.as_deref(), Some(DOESNT_READ), "{unreadable}");
    }
}

/// A start that works now and then, and a crash before it read anything, is no end of it.
#[tokio::test]
async fn one_that_crashes_on_its_news_still_doesnt_start() {
    let fails = || Takes::No("that session is asleep and did not start: x");
    let rig = Rig::new(Running::On);
    let lists = rig.state.lists.clone().unwrap();
    let gone = || vec![without_process("a1", SessionState::Failed)];
    rig.report(gone());
    rig.say(NOW);
    for m in [0, 4, 8] {
        rig.look(NOW + m * MINUTE, fails()).await;
    }
    assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
    let now = NOW + 2 * HOUR;
    assert!(rig.hears(now).await);
    rig.report(vec![idle("a1")]);
    rig.look(now + 10 * SECOND, Takes::Yes).await;
    rig.report(gone());
    rig.look(now + 2 * MINUTE, Takes::Yes).await;
    assert_eq!(rig.flag().as_deref(), Some(DOESNT_START));
    // The next one it reacts to, or is up for a while with.
    for acts in [true, false] {
        let now = now + 16 * MINUTE;
        rig.report(vec![idle("a1")]);
        if acts {
            lists.acted(&rig.id, now).unwrap();
        }
        rig.look(now, Takes::Yes).await;
        rig.look(now + MINUTE, Takes::Yes).await;
        assert_eq!(rig.flag(), None, "{acts}");
    }
}

/// What no list of its knows of is not so; what another list says of the same session is.
#[tokio::test]
async fn only_what_a_list_says_stands_on_an_assistant() {
    let rig = Rig::new(Running::On);
    rig.state.raise_flag("a1", DOESNT_READ, true).unwrap();
    let lists = rig.state.lists.clone().unwrap();
    let other = lists.make("claude", "acme/other", "Other", NOW).unwrap().id;
    let set = |h: &mut Head, l: &mut Whole| {
        h.machine = Some("m1".into());
        l.about.assistant = Some("a1".into());
        l.about.running = Running::On;
        Ok(())
    };
    lists.change(&other, ("x", "y"), NOW, set).unwrap();
    let says = |flag: Option<&str>| {
        // So often unread that it is so.
        let sql = "INSERT OR REPLACE INTO list_desk (list, told_at, unread, silent, flag)
             VALUES (?1, ?2, 4, 4, ?3)";
        let conn = lists.conn();
        conn.execute(sql, params![other, NOW as i64, flag]).unwrap();
    };
    says(Some(DOESNT_READ));
    rig.look(NOW + SECOND, Takes::Yes).await;
    assert_eq!(rig.flag().as_deref(), Some(DOESNT_READ));
    says(None);
    rig.look(NOW + 2 * SECOND, Takes::Yes).await;
    assert_eq!(rig.flag(), None);
}

/// An older server that ran for a while counted only what wasn't looked at.
#[tokio::test]
async fn what_an_older_server_left_flags_nobody() {
    let rig = Rig::new(Running::On);
    let lists = rig.state.lists.clone().unwrap();
    let sql = "INSERT INTO list_desk (list, told_at, unread, silent) VALUES (?1, ?2, 0, 5)";
    let conn = || lists.conn();
    conn().execute(sql, params![rig.id, NOW as i64]).unwrap();
    rig.look(NOW + 16 * MINUTE, Takes::Yes).await;
    assert_eq!(rig.flag(), None);
}

/// A notice to the one before it fails after another took over: that one still begins anew.
#[test]
fn a_notice_that_fails_gives_nothing_back_to_another_assistant() {
    let rig = Rig::new(Running::On);
    let lists = rig.state.lists.clone().unwrap();
    let sql = "INSERT INTO list_desk (list, told_at, unread, silent) VALUES (?1, ?2, 3, 3)";
    (lists.conn().execute(sql, params![rig.id, NOW as i64])).unwrap();
    let desk = || {
        let mut conn = lists.conn();
        let desk = desk_of(&conn.transaction().unwrap(), &rig.id, NOW);
        desk.unwrap().0
    };
    let was = desk();
    let now = NOW + HOUR;
    assert!(lists.claim(&rig.id, "a1", &was, &[], now).unwrap());
    rig.change(|_, l| l.about.assistant = Some("a2".into()));
    lists.unclaim(&rig.id, &was, &[], now, None).unwrap();
    assert_eq!((desk().unread, desk().silent), (0, 0));
    // The same one has what it had.
    rig.change(|_, l| l.about.assistant = Some("a1".into()));
    let sql = "UPDATE list_desk SET unread = 3, silent = 3, told_at = ?2 WHERE list = ?1";
    (lists.conn().execute(sql, params![rig.id, NOW as i64])).unwrap();
    assert!(lists.claim(&rig.id, "a1", &was, &[], now).unwrap());
    lists.unclaim(&rig.id, &was, &[], now, Some(now)).unwrap();
    assert_eq!((desk().unread, desk().silent, desk().failed), (3, 3, 1));
}
