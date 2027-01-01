use std::sync::Arc;

use serde_json::{json, Value};

use super::super::fake::{fake_fcm, register_phone_with, FakeFcm};
use super::super::{moved, news, presence, PushPrefs};
use super::*;
use crate::config::ListsCfg;
use crate::fleet::list::listed::mark;
use crate::fleet::list::{Running, Whole};
use crate::fleet::proto::{Automated, MachineReport, SessionInfo, SessionState, SessionStatus};
use crate::fleet::server::auth::FleetAuth;
use crate::fleet::server::lists::Head;
use crate::fleet::server::{FleetState, Settings};

const LEAD: &str = "lead";
/// How long after the last question the alert goes, and how long after a look at a view.
const EACH: Duration = Duration::from_millis(300);
const AWAY: Duration = Duration::from_millis(1500);

/// A fleet with the assistant `lead` of the list "Shop", and a phone that pushes reach.
struct Rig {
    state: Arc<FleetState>,
    fake: FakeFcm,
    list: String,
    dir: Arc<tempfile::TempDir>,
}

fn open(dir: &Path, fake: &FakeFcm, names: bool) -> Arc<FleetState> {
    let db = dir.join("fleet.db");
    let auth = FleetAuth::open(&db).unwrap();
    let prefs = PushPrefs {
        draws: true,
        clears: true,
        ..PushPrefs::default()
    };
    register_phone_with(&auth, Some(&prefs));
    let push = PushCfg {
        min_interval: EACH,
        idle_after: AWAY,
        include_names: names,
        ..fake.cfg(dir)
    };
    let settings = Settings {
        push,
        fleet_db: Some(db),
        lists: Some(ListsCfg::default()),
        ..Settings::default()
    };
    FleetState::new(auth, settings)
}

fn session(id: &str, state: SessionState) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        name: format!("Shop:{id}"),
        project: "o/shop".into(),
        profile: Some("claude".into()),
        status: Some(match state {
            SessionState::Working => SessionStatus::Busy,
            _ => SessionStatus::Idle,
        }),
        state,
        ..SessionInfo::default()
    }
}

fn working(id: &str) -> SessionInfo {
    session(id, SessionState::Working)
}

/// At a question dialog.
fn at_dialog(id: &str, call: &str) -> SessionInfo {
    SessionInfo {
        needs: Some("answer: Which colour? (Red · Blue)".into()),
        status: Some(SessionStatus::Waiting),
        dialog: Some(call.into()),
        ..session(id, SessionState::Blocked)
    }
}

/// At a permission prompt.
fn at_prompt(id: &str) -> SessionInfo {
    SessionInfo {
        needs: Some("approve Bash: git push origin main".into()),
        waiting_for: Some("permission".into()),
        status: Some(SessionStatus::Waiting),
        ..session(id, SessionState::Blocked)
    }
}

/// With a question that it only wrote.
fn in_text(id: &str) -> SessionInfo {
    SessionInfo {
        needs: Some("Should I go on with the cards?".into()),
        ..session(id, SessionState::Blocked)
    }
}

impl Rig {
    async fn new() -> Rig {
        Rig::with(false).await
    }

    async fn with(names: bool) -> Rig {
        let fake = fake_fcm().await;
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let state = open(dir.path(), &fake, names);
        let lists = state.lists.clone().unwrap();
        let list = lists.make("claude", "o/shop", "Shop", 1).unwrap().id;
        let rig = Rig {
            state,
            fake,
            list,
            dir,
        };
        rig.change(|_, l| {
            l.about.assistant = Some(LEAD.into());
            l.about.running = Running::On;
        });
        rig
    }

    /// The same fleet, after a restart of its server.
    fn restarted(&self) -> Rig {
        Rig {
            state: open(self.dir.path(), &self.fake, false),
            fake: self.fake.clone(),
            list: self.list.clone(),
            dir: self.dir.clone(),
        }
    }

    fn change(&self, f: impl FnOnce(&mut Head, &mut Whole)) {
        let lists = self.state.lists.clone().unwrap();
        let all = lists.change(&self.list, ("x", "y"), 1, |h, l| {
            f(h, l);
            Ok(())
        });
        all.unwrap();
    }

    fn asks(&self, n: u64, text: &str) {
        let q = json!({"text": text, "kind": "other", "at": n});
        self.change(|_, l| {
            l.questions.insert(n, serde_json::from_value(q).unwrap());
        });
    }

    fn answered(&self, n: u64) {
        let a = json!({"picked": 1, "at": 9, "source": "pressed"});
        self.change(|_, l| {
            l.questions.get_mut(&n).unwrap().answer = Some(serde_json::from_value(a).unwrap());
        });
    }

    fn request(&self, n: u64, who: &str, closed: Option<u64>) {
        let r = json!({
            "title": "Cart", "words": "", "asked_at": 1, "closed_at": closed,
            "who": [{"id": who, "name": who}],
        });
        self.change(|_, l| {
            l.requests.insert(n, serde_json::from_value(r).unwrap());
        });
    }

    fn run(&self, running: Running) {
        self.change(|_, l| l.about.running = running);
    }

    /// The assistant at rest, and `others`.
    fn report(&self, others: Vec<SessionInfo>) {
        let mut all = others;
        if !all.iter().any(|s| s.session_id == LEAD) {
            all.push(session(LEAD, SessionState::Done));
        }
        let report = MachineReport {
            machine: "mini-1".into(),
            sessions: all,
            ..MachineReport::default()
        };
        self.state
            .registry()
            .report("mini-1", report, Instant::now());
        self.state.bump();
    }

    /// The second machine has `s`, heard from `ago` seconds ago.
    fn elsewhere(&self, s: SessionInfo, ago: u64) {
        let report = MachineReport {
            machine: "mini-2".into(),
            sessions: vec![s],
            ..MachineReport::default()
        };
        let at = Instant::now() - Duration::from_secs(ago);
        self.state.registry().report("mini-2", report, at);
        self.state.bump();
    }

    /// Start with `others`, as they are before anything happens.
    async fn start(&self, others: Vec<SessionInfo>) {
        self.report(others);
        self.state.start_push();
        tokio::time::sleep(Duration::from_millis(600)).await;
    }

    fn says_presence(&self, app: bool, focused: bool) {
        let report = presence::Report {
            focused: Some(focused),
            idle_ms: 0,
            view: Some(if app { "app" } else { "view" }.into()),
            app,
        };
        self.state.presence_report("phone", report);
    }

    /// `(session, body)` of each push so far; the body `clear` for one that removes.
    fn sent(&self) -> Vec<(String, String)> {
        let said = |v: &Value| v.as_str().unwrap_or("clear").to_owned();
        let all = self.fake.messages();
        let all = all.iter().filter(|m| m["data"]["scope"] != "finished");
        all.map(|m| (said(&m["data"]["session"]), said(&m["data"]["body"])))
            .collect()
    }

    /// What was sent once it is `n`, and no more comes.
    async fn all(&self, n: usize) -> Vec<(String, String)> {
        for _ in 0..500 {
            if self.sent().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        quiet().await;
        self.sent()
    }
}

/// Longer than anything due takes to go.
async fn quiet() {
    tokio::time::sleep(AWAY + Duration::from_millis(1300)).await;
}

fn pushes(all: &[(&str, &str)]) -> Vec<(String, String)> {
    let one = |(s, b): &(&str, &str)| (s.to_string(), b.to_string());
    all.iter().map(one).collect()
}

#[tokio::test]
async fn a_question_alerts_once_a_later_one_again_and_the_last_answer_removes_it() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    let first = (LEAD, "1 question for you");
    assert_eq!(rig.all(1).await, pushes(&[first]));
    let m = &rig.fake.messages()[0]["data"];
    assert_eq!(m["title"], "pooltime");
    assert_eq!(m["event"], "needs_input");
    assert_eq!(m["url"], "pooltime://session/lead");
    rig.asks(2, "And the cart?");
    let second = (LEAD, "2 questions for you");
    assert_eq!(rig.all(2).await, pushes(&[first, second]));
    // One of two: what it told of is still open.
    rig.answered(1);
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[first, second]));
    rig.answered(2);
    assert_eq!(rig.all(3).await, pushes(&[first, second, (LEAD, "clear")]));
}

#[tokio::test]
async fn questions_that_come_close_together_are_one_alert() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    for n in 1..=5 {
        rig.asks(n, "And this?");
        tokio::time::sleep(EACH / 6).await;
    }
    assert_eq!(rig.all(1).await, pushes(&[(LEAD, "5 questions for you")]));
}

/// At a view, and with the phone app open: what is answered meanwhile alerts nobody, and the rest goes once
/// they have left.
#[tokio::test]
async fn an_alert_waits_while_its_owner_looks() {
    for app in [false, true] {
        let rig = Rig::new().await;
        rig.start(vec![]).await;
        rig.says_presence(app, true);
        tokio::time::sleep(Duration::from_millis(100)).await;
        rig.asks(1, "Build the card like this?");
        rig.asks(2, "And the cart?");
        for _ in 0..4 {
            tokio::time::sleep(AWAY / 3).await;
            rig.says_presence(app, true);
        }
        assert_eq!(rig.sent(), pushes(&[]), "app: {app}");
        rig.answered(1);
        rig.says_presence(app, false);
        let all = rig.all(1).await;
        assert_eq!(all, pushes(&[(LEAD, "1 question for you")]), "app: {app}");
    }
}

/// The phone app holds back only these alerts.
#[tokio::test]
async fn other_sessions_alert_as_before() {
    let rig = Rig::new().await;
    rig.start(vec![working("mine"), working("done")]).await;
    rig.says_presence(true, true);
    rig.report(vec![
        at_dialog("mine", "t1"),
        session("done", SessionState::Done),
    ]);
    let mut all = rig.all(2).await;
    all.sort();
    let expect = [
        ("done", "A session finished"),
        ("mine", "A session needs your input"),
    ];
    assert_eq!(all, pushes(&expect));
}

/// A dialog and a permission prompt of sessions that an assistant looks after, started by the owner or tagged
/// automated, are among its questions. What they finish, flag, tell or only write alerts nobody.
#[tokio::test]
async fn a_session_that_is_looked_after_alerts_only_through_its_assistant() {
    let rig = Rig::new().await;
    for (n, who) in ["cards", "tagged", "writes", "ends", "flags"]
        .iter()
        .enumerate()
    {
        rig.request(n as u64 + 1, who, None);
    }
    rig.state.tag("tagged", Some(Automated::default())).unwrap();
    let all = ["cards", "tagged", "writes", "ends", "flags"];
    rig.start(all.map(working).into()).await;
    rig.report(vec![
        working("cards"),
        working("tagged"),
        in_text("writes"),
        session("ends", SessionState::Done),
        working("flags"),
    ]);
    news(&rig.state, "cards", "The build is green").await;
    let rec = serde_json::from_value(json!({
        "id": "m1", "session_id": "cards", "from": "mini-1", "to": "mini-2", "state": "done",
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
    }));
    moved(&rig.state, &rec.unwrap()).await;
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[]));
    rig.state
        .raise_flag("flags", "Plug in your iPhone", false)
        .unwrap();
    rig.report(vec![
        at_dialog("cards", "t1"),
        at_prompt("tagged"),
        in_text("writes"),
        session("ends", SessionState::Done),
        working("flags"),
    ]);
    let alert = (LEAD, "3 questions for you");
    assert_eq!(rig.all(1).await, pushes(&[alert]));
    // All are settled.
    rig.state.settle_flag("flags").unwrap();
    rig.report(all.map(working).into());
    assert_eq!(rig.all(2).await, pushes(&[alert, (LEAD, "clear")]));
}

/// The same words later are another question of that session.
#[tokio::test]
async fn a_session_that_asks_again_alerts_again() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![working("cards")]).await;
    let alert = (LEAD, "1 question for you");
    rig.report(vec![at_dialog("cards", "t1")]);
    assert_eq!(rig.all(1).await, pushes(&[alert]));
    rig.report(vec![working("cards")]);
    assert_eq!(rig.all(2).await, pushes(&[alert, (LEAD, "clear")]));
    rig.report(vec![at_dialog("cards", "t2")]);
    let all = pushes(&[alert, (LEAD, "clear"), alert]);
    assert_eq!(rig.all(3).await, all);
}

/// Paused, turned off or stopped, an assistant speaks for nobody: what its sessions ask they say themselves,
/// but not what its alert told of.
#[tokio::test]
async fn without_its_assistant_a_session_alerts_itself_and_never_twice() {
    let case = |(how, told): (&'static str, bool)| async move {
        let rig = Rig::new().await;
        rig.request(1, "cards", None);
        rig.start(vec![working("cards")]).await;
        if !told {
            // So that the alert is still to come.
            rig.says_presence(false, true);
        }
        rig.report(vec![at_dialog("cards", "t1")]);
        if told {
            assert_eq!(rig.all(1).await.len(), 1, "{how}");
        } else {
            tokio::time::sleep(Duration::from_millis(700)).await;
        }
        match how {
            "paused" => rig.run(Running::Paused),
            "off" => rig.run(Running::Off),
            "closed" => rig.request(1, "cards", Some(5)),
            _ => {
                let mut lead = session(LEAD, SessionState::Stopped);
                lead.status = None;
                rig.report(vec![at_dialog("cards", "t1"), lead]);
            }
        }
        // What `pooltime view` does within seconds.
        crate::fleet::server::routes::setup::note_paused(&rig.state).await;
        let own = ("cards", "A session needs your input");
        let alert = (LEAD, "1 question for you");
        let expect = match told {
            false => pushes(&[own]),
            true => pushes(&[alert]),
        };
        let all = rig.all(expect.len()).await;
        assert_eq!(all, expect, "{how}, told: {told}");
        // Whoever told of it, that goes once it is settled.
        let gone = expect[0].0.clone();
        let mut works = vec![working("cards")];
        if how == "stopped" {
            let mut lead = session(LEAD, SessionState::Stopped);
            lead.status = None;
            works.push(lead);
        }
        rig.report(works);
        let all = rig.all(2).await;
        assert_eq!(all[1..], [(gone, "clear".into())], "{how}, told: {told}");
    };
    // Each waits for time to pass, so all at once.
    let cases = [
        ("paused", false),
        ("paused", true),
        ("off", false),
        ("off", true),
        ("stopped", false),
        ("stopped", true),
        ("closed", false),
        ("closed", true),
    ];
    futures_util::future::join_all(cases.map(case)).await;
}

/// A question that a session only wrote was its assistant's to answer: closing its request alerts nobody.
/// Once the assistant is paused it is the owner's.
#[tokio::test]
async fn what_a_session_only_wrote_is_the_owners_once_its_assistant_rests() {
    for (pause, expect) in [
        (false, vec![]),
        (true, vec![("cards", "A session needs your input")]),
    ] {
        let rig = Rig::new().await;
        rig.request(1, "cards", None);
        rig.start(vec![working("cards")]).await;
        rig.report(vec![in_text("cards")]);
        tokio::time::sleep(Duration::from_millis(700)).await;
        match pause {
            true => rig.run(Running::Paused),
            false => rig.request(1, "cards", Some(5)),
        }
        crate::fleet::server::routes::setup::note_paused(&rig.state).await;
        assert_eq!(
            rig.all(expect.len()).await,
            pushes(&expect),
            "pause: {pause}"
        );
    }
}

/// With its assistant stopped, one that never alerts by itself is still among the questions.
#[tokio::test]
async fn nothing_falls_through_when_the_assistant_was_stopped() {
    let rig = Rig::new().await;
    rig.request(1, "tagged", None);
    rig.state.tag("tagged", Some(Automated::default())).unwrap();
    let mut lead = session(LEAD, SessionState::Stopped);
    lead.status = None;
    rig.start(vec![working("tagged"), lead.clone()]).await;
    rig.report(vec![at_prompt("tagged"), lead]);
    assert_eq!(rig.all(1).await, pushes(&[(LEAD, "1 question for you")]));
}

/// What the session alerted of itself is not told once more when an assistant takes it on.
#[tokio::test]
async fn what_a_session_told_itself_its_assistant_does_not_repeat() {
    let rig = Rig::new().await;
    rig.start(vec![working("cards")]).await;
    rig.report(vec![at_dialog("cards", "t1")]);
    let own = ("cards", "A session needs your input");
    assert_eq!(rig.all(1).await, pushes(&[own]));
    rig.request(1, "cards", None);
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[own]), "its own notification stays");
    rig.report(vec![working("cards")]);
    assert_eq!(rig.all(2).await, pushes(&[own, ("cards", "clear")]));
}

/// The assistant's own flag that points at its questions is no more than they are; one that is set while
/// none is open counts.
#[tokio::test]
async fn the_assistants_own_waits_are_part_of_its_alert() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    rig.state
        .raise_flag(LEAD, "Answer my questions", false)
        .unwrap();
    rig.report(vec![in_text(LEAD)]);
    let first = (LEAD, "1 question for you");
    assert_eq!(rig.all(1).await, pushes(&[first]));
    // Its own dialog is one more.
    rig.report(vec![at_dialog(LEAD, "t1")]);
    let second = (LEAD, "2 questions for you");
    assert_eq!(rig.all(2).await, pushes(&[first, second]));
}

#[tokio::test]
async fn after_a_restart_nothing_is_told_twice_and_nothing_is_lost() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![working("cards")]).await;
    rig.asks(1, "Build the card like this?");
    rig.report(vec![at_dialog("cards", "t1")]);
    let first = (LEAD, "2 questions for you");
    assert_eq!(rig.all(1).await, pushes(&[first]));
    // One more, held back until the server went.
    rig.says_presence(false, true);
    rig.asks(2, "And the cart?");
    tokio::time::sleep(Duration::from_millis(700)).await;
    let dir = rig.dir.clone();
    let again = rig.restarted();
    drop(rig);
    again.start(vec![at_dialog("cards", "t1")]).await;
    let second = (LEAD, "3 questions for you");
    assert_eq!(again.all(2).await, pushes(&[first, second]));
    drop(again);
    drop(dir);
}

#[tokio::test]
async fn with_names_one_question_shows_its_words_and_more_their_number() {
    let rig = Rig::with(true).await;
    rig.start(vec![]).await;
    rig.asks(
        1,
        "Build the card like this, with token=abcdefghijklmnop1234 in it?",
    );
    rig.all(1).await;
    rig.asks(2, "And the cart?");
    rig.all(2).await;
    let all = rig.fake.messages();
    let said = |i: usize| {
        (
            all[i]["data"]["title"].clone(),
            all[i]["data"]["body"].clone(),
        )
    };
    let (title, body) = said(0);
    assert_eq!(title, "Shop");
    let body = body.as_str().unwrap();
    assert!(body.starts_with("Build the card like this"), "{body}");
    assert!(!body.contains("abcdefghijklmnop1234"), "{body}");
    assert_eq!(said(1), (json!("Shop"), json!("2 questions for you")));
}

#[tokio::test]
async fn a_refused_push_is_tried_again_and_a_phone_without_needs_you_gets_none() {
    let rig = Rig::new().await;
    rig.fake.refuse(&["live-token"]);
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[]));
    let sender = rig.state.push.sender.as_ref().unwrap();
    assert!(
        !sender.lock().await.alerts.desks[&rig.list].new.is_empty(),
        "not told"
    );
    rig.fake.refuse(&[]);
    sender.lock().await.limiter.reached("live-token");
    assert_eq!(rig.all(1).await, pushes(&[(LEAD, "1 question for you")]));

    let deaf = Rig::new().await;
    let prefs = PushPrefs {
        needs_input: false,
        ..PushPrefs::default()
    };
    register_phone_with(&deaf.state.auth, Some(&prefs));
    deaf.start(vec![]).await;
    deaf.asks(1, "Build the card like this?");
    quiet().await;
    assert_eq!(deaf.sent(), pushes(&[]));
}

fn key(of: &str, id: Option<&str>, words: &str) -> Key {
    Key {
        of: of.into(),
        id: id.map(str::to_owned),
        words: words.into(),
    }
}

#[test]
fn one_thing_is_known_again() {
    for (a, b, same) in [
        (key("Q7", None, ""), key("Q7", None, ""), true),
        (key("Q7", None, ""), key("Q8", None, ""), false),
        (key("s", Some("t1"), "w"), key("s", Some("t1"), "x"), true),
        (key("s", Some("t1"), "w"), key("s", Some("t2"), "w"), false),
        // Its id shows a little later, or is another one once the call is written.
        (key("s", None, "w"), key("s", Some("t1"), "w"), true),
        (key("s", None, "w"), key("s", Some("t1"), "x"), false),
        (
            key("s", Some("unwritten:1"), "w"),
            key("s", Some("t1"), "w"),
            true,
        ),
        (key("s", Some("t1"), "w"), key("u", Some("t1"), "w"), false),
    ] {
        assert_eq!((a.is(&b), b.is(&a)), (same, same), "{a:?} {b:?}");
    }
}

/// A question that comes a moment after the last is waited for, but not for ever; and two alerts keep apart.
#[test]
fn an_alert_is_due_when_it_settled() {
    let t0 = Instant::now();
    let s = Duration::from_secs;
    let pace = Pace {
        each: s(60),
        between: s(300),
    };
    let item = |n: u64| Item {
        keys: vec![Key::asked("l", &format!("Q{n}"))],
        session: None,
        flag: None,
        says: None,
    };
    let mut a = Alerts::default();
    let mut all = Vec::new();
    let mut at = |a: &mut Alerts, n: Option<u64>, t: u64| {
        all.extend(n.map(item));
        let mut look = Look {
            sessions: HashMap::new(),
            away: HashSet::new(),
            asked: all.iter().map(|i: &Item| i.keys[0].of.clone()).collect(),
            boards_away: HashSet::new(),
            early: false,
        };
        a.look(&mut look, &[("l", all.as_slice())], t0 + s(t));
        a.due("l", pace, t0 + s(t))
    };
    assert!(!at(&mut a, Some(1), 0));
    assert!(!at(&mut a, Some(2), 50), "one just came");
    assert!(!at(&mut a, Some(3), 100));
    assert!(!at(&mut a, Some(4), 150));
    assert!(at(&mut a, Some(5), 180), "long enough");
    let told: Vec<Item> = (1..=5).map(item).collect();
    a.told("l", LEAD, &told, HashSet::new(), t0 + s(180));
    assert!(!at(&mut a, None, 400), "nothing new");
    assert!(!at(&mut a, Some(6), 410));
    assert!(!at(&mut a, None, 475), "too soon after the last alert");
    assert!(at(&mut a, None, 480));
}

/// A machine that isn't heard for a moment, an assistant that is stopped or paused and back: what the alert
/// told of is still open, so it stays, and is not told again.
#[tokio::test]
async fn an_alert_stays_while_nobody_knows_that_it_is_settled() {
    let case = |how: &'static str| async move {
        let rig = Rig::new().await;
        rig.request(1, "cards", None);
        rig.start(vec![]).await;
        let elsewhere = |ago| rig.elsewhere(at_dialog("cards", "t1"), ago);
        let lead = |stopped: bool| {
            let mut lead = session(LEAD, SessionState::Done);
            if stopped {
                (lead.state, lead.status) = (SessionState::Stopped, None);
            }
            rig.report(vec![lead]);
        };
        match how {
            "paused" => rig.asks(1, "Build the card like this?"),
            _ => elsewhere(0),
        }
        let alert = pushes(&[(LEAD, "1 question for you")]);
        assert_eq!(rig.all(1).await, alert, "{how}");
        match how {
            "offline" => elsewhere(20),
            "stopped" => lead(true),
            _ => rig.run(Running::Paused),
        }
        quiet().await;
        assert_eq!(rig.sent(), alert, "{how}");
        match how {
            "offline" => elsewhere(0),
            "stopped" => lead(false),
            _ => rig.run(Running::On),
        }
        quiet().await;
        assert_eq!(rig.sent(), alert, "{how}, and back");
    };
    futures_util::future::join_all(["offline", "stopped", "paused"].map(case)).await;
}

/// Answered while it is paused, or turned off for good: its questions are over.
#[tokio::test]
async fn an_alert_goes_when_its_question_is_over_without_its_assistant() {
    let case = |off: bool| async move {
        let rig = Rig::new().await;
        rig.start(vec![]).await;
        rig.asks(1, "Build the card like this?");
        rig.all(1).await;
        match off {
            true => rig.run(Running::Off),
            false => {
                rig.run(Running::Paused);
                rig.answered(1);
            }
        }
        let all = pushes(&[(LEAD, "1 question for you"), (LEAD, "clear")]);
        assert_eq!(rig.all(2).await, all, "off: {off}");
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// The assistant's news and a move of it take the alert's place, so they say what it said, and go with it.
#[tokio::test]
async fn what_covers_an_alert_says_it_too() {
    let case = |is_move: bool| async move {
        let rig = Rig::new().await;
        rig.start(vec![]).await;
        rig.asks(1, "Build the card like this?");
        rig.all(1).await;
        let said = match is_move {
            true => {
                let rec = serde_json::from_value(json!({
                    "id": "m1", "session_id": LEAD, "from": "mini-1", "to": "mini-2", "state": "done",
                    "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
                }));
                moved(&rig.state, &rec.unwrap()).await;
                "A session · 1 question for you"
            }
            false => {
                news(&rig.state, LEAD, "The build is green").await;
                "A session has news for you · 1 question for you"
            }
        };
        let first = (LEAD, "1 question for you");
        let all = [first, (LEAD, said), (LEAD, "clear")];
        assert_eq!(rig.all(2).await, pushes(&all[..2]));
        rig.answered(1);
        assert_eq!(rig.all(3).await, pushes(&all));
        // Without an alert they are as ever.
        news(&rig.state, LEAD, "The build is red").await;
        assert_eq!(rig.all(4).await[3].1, "A session has news for you");
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// Whoever told of it, and whoever would tell of it after a restart of the server.
#[tokio::test]
async fn a_dialog_is_told_of_once_also_across_a_restart() {
    let case = |itself: bool| async move {
        let rig = Rig::new().await;
        if !itself {
            rig.request(1, "cards", None);
        }
        rig.start(vec![working("cards")]).await;
        rig.report(vec![at_dialog("cards", "t1")]);
        let who = if itself { "cards" } else { LEAD };
        assert_eq!(rig.all(1).await[0].0, who);
        let dir = rig.dir.clone();
        let again = rig.restarted();
        drop(rig);
        again.start(vec![at_dialog("cards", "t1")]).await;
        match itself {
            true => again.request(1, "cards", None),
            false => {
                again.run(Running::Paused);
                crate::fleet::server::routes::setup::note_paused(&again.state).await;
            }
        }
        quiet().await;
        assert_eq!(
            again.sent().len(),
            1,
            "itself: {itself}: {:?}",
            again.sent()
        );
        drop(again);
        drop(dir);
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// Two prompts in the same words are two things, also side by side and right after one another.
#[tokio::test]
async fn the_next_prompt_in_the_same_words_alerts() {
    let case = |beside: bool| async move {
        let rig = Rig::new().await;
        rig.request(1, "cards", None);
        rig.start(vec![working("cards")]).await;
        let at = |ids: &[&str]| SessionInfo {
            prompt_hooks: ids.iter().map(|s| s.to_string()).collect(),
            ..at_prompt("cards")
        };
        rig.report(vec![at(&["p1"])]);
        rig.all(1).await;
        rig.report(vec![match beside {
            true => at(&["p1", "p2"]),
            false => at(&["p2"]),
        }]);
        let all = rig.all(2).await;
        let second = all.iter().filter(|(_, b)| b != "clear").nth(1);
        let said = if beside {
            "2 questions for you"
        } else {
            "1 question for you"
        };
        assert_eq!(second, Some(&(LEAD.into(), said.into())), "{all:?}");
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// A flag and a question on its board are one thing to go to, and the alert stays until both are settled.
#[tokio::test]
async fn an_alert_of_a_flag_and_a_board_goes_with_the_last_of_them() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![working("cards")]).await;
    let board = |waiting| SessionInfo {
        board: Some(crate::fleet::proto::SessionBoard {
            live: true,
            waiting,
            ..Default::default()
        }),
        ..working("cards")
    };
    rig.state
        .raise_flag("cards", "Plug in your iPhone", false)
        .unwrap();
    rig.report(vec![board(1)]);
    let alert = (LEAD, "1 question for you");
    assert_eq!(rig.all(1).await, pushes(&[alert]));
    rig.state.settle_flag("cards").unwrap();
    rig.report(vec![board(1)]);
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[alert]));
    rig.report(vec![board(0)]);
    assert_eq!(rig.all(2).await, pushes(&[alert, (LEAD, "clear")]));
}

/// What the assistant told of by itself before its list was on stays, and is not told again.
#[tokio::test]
async fn what_the_assistant_told_itself_stays_once_its_list_is_on() {
    let rig = Rig::new().await;
    rig.run(Running::Off);
    rig.start(vec![]).await;
    rig.report(vec![at_dialog(LEAD, "t1")]);
    let own = (LEAD, "A session needs your input");
    assert_eq!(rig.all(1).await, pushes(&[own]));
    rig.run(Running::On);
    quiet().await;
    assert_eq!(rig.sent(), pushes(&[own]));
    rig.report(vec![]);
    assert_eq!(rig.all(2).await, pushes(&[own, (LEAD, "clear")]));
}

/// The server that comes after a restart knows what the phones show: the assistant's news says so, and the
/// alert goes once it is over.
#[tokio::test]
async fn an_alert_outlasts_a_restart() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    let first = (LEAD, "1 question for you");
    assert_eq!(rig.all(1).await, pushes(&[first]));
    let dir = rig.dir.clone();
    let again = rig.restarted();
    drop(rig);
    again.start(vec![]).await;
    news(&again.state, LEAD, "The build is green").await;
    let second = (LEAD, "A session has news for you · 1 question for you");
    assert_eq!(again.all(2).await, pushes(&[first, second]));
    again.answered(1);
    assert_eq!(
        again.all(3).await,
        pushes(&[first, second, (LEAD, "clear")])
    );
    drop(again);
    drop(dir);
}

/// Before its machine reported to a server that just started, nobody knows of a session.
#[tokio::test]
async fn an_alert_waits_for_the_machines_after_a_restart() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![]).await;
    rig.elsewhere(at_dialog("cards", "t1"), 0);
    let first = (LEAD, "1 question for you");
    assert_eq!(rig.all(1).await, pushes(&[first]));
    let dir = rig.dir.clone();
    let again = rig.restarted();
    drop(rig);
    again.start(vec![]).await;
    quiet().await;
    assert_eq!(again.sent(), pushes(&[first]));
    again.elsewhere(at_dialog("cards", "t1"), 0);
    quiet().await;
    assert_eq!(again.sent(), pushes(&[first]));
    again.elsewhere(working("cards"), 0);
    assert_eq!(again.all(2).await, pushes(&[first, (LEAD, "clear")]));
    drop(again);
    drop(dir);
}

#[tokio::test]
async fn a_flag_that_was_pushed_is_not_told_again_by_an_assistant() {
    let rig = Rig::new().await;
    rig.start(vec![working("cards")]).await;
    rig.state
        .raise_flag("cards", "Plug in your iPhone", false)
        .unwrap();
    rig.state.bump();
    assert_eq!(rig.all(1).await[0].0, "cards");
    rig.request(1, "cards", None);
    quiet().await;
    assert_eq!(rig.sent().len(), 1, "{:?}", rig.sent());
}

/// An alert that takes the place of another stands for what that told of too.
#[tokio::test]
async fn a_second_alert_keeps_what_the_first_told_of() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![]).await;
    rig.elsewhere(at_dialog("cards", "t1"), 0);
    rig.all(1).await;
    rig.elsewhere(at_dialog("cards", "t1"), 20);
    quiet().await;
    rig.asks(1, "Build the card like this?");
    rig.all(2).await;
    rig.elsewhere(at_dialog("cards", "t1"), 0);
    rig.answered(1);
    quiet().await;
    let one = (LEAD, "1 question for you");
    assert_eq!(rig.sent(), pushes(&[one, one]));
    rig.elsewhere(working("cards"), 0);
    assert_eq!(rig.all(3).await, pushes(&[one, one, (LEAD, "clear")]));
}

/// A board is written anew, and a dialog is on another session's board for a while: neither alerts twice.
#[tokio::test]
async fn what_is_away_for_a_moment_is_no_news_when_it_is_back() {
    let case = |is_board: bool| async move {
        let rig = Rig::new().await;
        rig.request(1, "cards", None);
        rig.start(vec![working("cards")]).await;
        let with = |id: &str, b: crate::fleet::proto::SessionBoard| SessionInfo {
            board: Some(b),
            ..working(id)
        };
        let board = |live| crate::fleet::proto::SessionBoard {
            live,
            waiting: 1,
            ..Default::default()
        };
        let cover = crate::fleet::proto::Cover {
            session: "cards".into(),
            dialog: Some("t1".into()),
            ..Default::default()
        };
        let other = crate::fleet::proto::SessionBoard {
            live: true,
            covers: vec![cover],
            ..Default::default()
        };
        let (asks, away) = match is_board {
            true => (
                vec![with("cards", board(true))],
                vec![with("cards", board(false))],
            ),
            false => {
                let asks = at_dialog("cards", "t1");
                (vec![asks.clone()], vec![asks, with("other", other)])
            }
        };
        let alert = (LEAD, "1 question for you");
        rig.report(asks.clone());
        rig.all(1).await;
        rig.report(away);
        quiet().await;
        rig.report(asks);
        quiet().await;
        assert_eq!(rig.sent(), pushes(&[alert]), "board: {is_board}");
        rig.report(vec![match is_board {
            true => with(
                "cards",
                crate::fleet::proto::SessionBoard {
                    live: true,
                    ..Default::default()
                },
            ),
            false => working("cards"),
        }]);
        assert_eq!(
            rig.all(2).await,
            pushes(&[alert, (LEAD, "clear")]),
            "board: {is_board}"
        );
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// What the assistant asks itself while it is paused stays when what its alert told of is settled.
#[tokio::test]
async fn the_assistants_own_dialog_outlasts_its_alert() {
    let rig = Rig::new().await;
    rig.request(1, "cards", None);
    rig.start(vec![working("cards")]).await;
    rig.report(vec![at_dialog("cards", "t1")]);
    rig.all(1).await;
    rig.run(Running::Paused);
    tokio::time::sleep(Duration::from_millis(700)).await;
    rig.report(vec![at_dialog("cards", "t1"), at_dialog(LEAD, "t9")]);
    let all = [
        (LEAD, "1 question for you"),
        (LEAD, "A session needs your input · 1 question for you"),
        (LEAD, "clear"),
    ];
    assert_eq!(rig.all(2).await, pushes(&all[..2]));
    rig.report(vec![working("cards"), at_dialog(LEAD, "t9")]);
    quiet().await;
    assert_eq!(rig.sent(), pushes(&all[..2]));
    rig.report(vec![working("cards")]);
    assert_eq!(rig.all(3).await, pushes(&all));
}

/// A phone that did not get the alert gets it late, and not while nobody can answer.
#[tokio::test]
async fn a_late_alert_never_counts_to_none() {
    use crate::fleet::server::auth::{Platform, Principal, Role};
    let rig = Rig::new().await;
    let tablet = Principal {
        role: Role::View,
        name: "tablet".into(),
    };
    let prefs = PushPrefs {
        draws: true,
        ..PushPrefs::default()
    };
    let auth = &rig.state.auth;
    auth.push_register(&tablet, "second-token", Platform::Android, Some(&prefs))
        .unwrap();
    rig.request(1, "cards", None);
    rig.fake.refuse(&["second-token"]);
    rig.start(vec![]).await;
    rig.elsewhere(at_dialog("cards", "t1"), 0);
    rig.all(1).await;
    rig.elsewhere(at_dialog("cards", "t1"), 20);
    tokio::time::sleep(Duration::from_millis(600)).await;
    rig.fake.refuse(&[]);
    let sender = rig.state.push.sender.as_ref().unwrap();
    sender.lock().await.limiter.reached("second-token");
    quiet().await;
    let one = (LEAD, "1 question for you");
    assert_eq!(rig.sent(), pushes(&[one]));
    rig.elsewhere(at_dialog("cards", "t1"), 0);
    assert_eq!(rig.all(2).await, pushes(&[one, one]));
}

/// A flag on the session of a stopped assistant goes in the alert's place, and the alert stays when only the
/// flag is settled.
#[tokio::test]
async fn a_settled_flag_of_the_assistant_removes_no_alert() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    rig.all(1).await;
    let mut lead = session(LEAD, SessionState::Stopped);
    lead.status = None;
    rig.report(vec![lead]);
    tokio::time::sleep(Duration::from_millis(700)).await;
    rig.state
        .raise_flag(LEAD, "Start your assistant", false)
        .unwrap();
    rig.state.bump();
    let all = [
        (LEAD, "1 question for you"),
        (LEAD, "A session needs you · 1 question for you"),
        (LEAD, "clear"),
    ];
    assert_eq!(rig.all(2).await, pushes(&all[..2]));
    rig.report(vec![]);
    rig.state.settle_flag(LEAD).unwrap();
    rig.state.bump();
    quiet().await;
    assert_eq!(rig.sent(), pushes(&all[..2]));
    rig.answered(1);
    assert_eq!(rig.all(3).await, pushes(&all));
}

/// A phone that wants no questions hears of a move as ever.
#[tokio::test]
async fn a_phone_without_questions_gets_a_move_as_it_is() {
    let rig = Rig::new().await;
    rig.start(vec![]).await;
    rig.asks(1, "Build the card like this?");
    rig.all(1).await;
    let prefs = PushPrefs {
        needs_input: false,
        draws: true,
        ..PushPrefs::default()
    };
    register_phone_with(&rig.state.auth, Some(&prefs));
    let rec = serde_json::from_value(json!({
        "id": "m1", "session_id": LEAD, "from": "mini-1", "to": "mini-2", "state": "done",
        "created_at": "2026-01-01T00:00:00Z", "updated_at": "2026-01-01T00:00:00Z",
    }));
    moved(&rig.state, &rec.unwrap()).await;
    let all = rig.fake.messages();
    let last = &all.last().unwrap()["data"];
    assert_eq!(
        (&last["event"], &last["body"]),
        (&json!("moved"), &json!("A session"))
    );
}

/// The page, the assistant's row and the phone count the same things.
#[tokio::test]
async fn what_alerts_is_what_the_page_says() {
    let board = |mut s: SessionInfo| {
        s.board = Some(crate::fleet::proto::SessionBoard {
            waiting: 2,
            asks: Some("Which size?".into()),
            live: true,
            ..Default::default()
        });
        s
    };
    let cases = |id: &str| {
        vec![
            ("works", 0, working(id)),
            ("dialog", 1, at_dialog(id, "t1")),
            ("prompt", 1, at_prompt(id)),
            ("in its text", 0, in_text(id)),
            ("board", 1, board(working(id))),
            ("board and dialog", 1, board(at_dialog(id, "t1"))),
            ("board, and a guess by its text", 1, board(in_text(id))),
        ]
    };
    for (who, asked) in [("s1", 0), ("s1", 1), (LEAD, 0), (LEAD, 1)] {
        let mut all = cases(who);
        if who == "s1" {
            all.push(("flag", 1, working(who)));
            all.push(("flag and board", 1, board(working(who))));
        }
        for (name, mut want, s) in all {
            let rig = Rig::new().await;
            rig.request(1, "s1", None);
            if asked > 0 {
                rig.asks(1, "Build the card like this?");
            }
            rig.report(vec![s.clone()]);
            if name.starts_with("flag") {
                let flag = rig.state.raise_flag(who, "Plug in your phone", false);
                flag.unwrap();
                rig.report(vec![s]);
            }
            // What the assistant only says is for its owner, unless a question on its list says it.
            want = match (who, asked, name) {
                (LEAD, 0, "in its text") => 1,
                (LEAD, 1, "board" | "board, and a guess by its text") => 0,
                _ => want,
            };
            let lists = crate::fleet::server::lists::asking::see(&rig.state).await;
            let snap = rig.state.registry().snapshot(Instant::now());
            let alerts = items(&lists[0], &snap, Instant::now()).len();
            let open = (lists[0].whole).open("claude", "o/shop", &snap.sessions);
            let case = format!("{who}, {name}, {asked} asked");
            assert_eq!((alerts, open.len()), (want + asked, want + asked), "{case}");
        }
    }
}

/// What of `who` waits for the owner: by the list's page, and by every view of the session itself.
async fn waits_of(rig: &Rig, who: &str) -> (Vec<String>, bool) {
    // The second look has what the first one told the registry.
    crate::fleet::server::lists::asking::see(&rig.state).await;
    let lists = crate::fleet::server::lists::asking::see(&rig.state).await;
    let snap = rig.state.registry().snapshot(Instant::now());
    let open = (lists[0].whole).open("claude", "o/shop", &snap.sessions);
    let its = open
        .into_iter()
        .filter(|o| o.session.as_deref() == Some(who));
    let s = snap.sessions.iter().find(|s| s.info.is(who)).unwrap();
    (its.map(|o| o.text).collect(), watch::needs_owner(s))
}

const DRAWN: &str = "answer the question about the pictures";

/// What its agent reports of a session whose turn ended on a text that Claude Code reads as a question.
fn wrote(id: &str, needs: &str) -> SessionInfo {
    SessionInfo {
        needs: Some(needs.into()),
        ..session(id, SessionState::Blocked)
    }
}

/// The list's question 1 about request 1 stands for `need`.
fn stands_for(rig: &Rig, at: u64, need: Value) {
    let mut q = json!({"text": "Like these three?", "kind": "look", "at": at, "request": 1});
    q["need"] = need;
    rig.change(|_, l| {
        l.questions.insert(1, serde_json::from_value(q).unwrap());
    });
}

/// A session wrote to its assistant that its pictures are final, and its turn ended. Claude Code reads that
/// as a question, and the assistant has asked the real one on its list: that is the only one.
#[tokio::test]
async fn what_a_session_wrote_is_no_question_beside_the_one_on_the_list() {
    let its = json!({"session": "drawn", "text": mark(DRAWN)});
    // While its request is open its assistant answers it, whatever is on the list.
    for need in [None, Some(json!(null)), Some(its.clone())] {
        let rig = Rig::new().await;
        rig.request(1, "drawn", None);
        if let Some(need) = need {
            stands_for(&rig, 1, need);
        }
        rig.report(vec![wrote("drawn", DRAWN)]);
        assert_eq!(waits_of(&rig, "drawn").await.0, [""; 0]);
    }
    // Once that is closed, or the assistant rests, it is the owner's: but for what is asked on the list.
    for (need, shows) in [
        (its, false),
        // The question says nothing of it, or is about another need or session.
        (json!(null), true),
        (
            json!({"session": "drawn", "text": mark("say which database")}),
            true,
        ),
        (json!({"session": "other", "text": mark(DRAWN)}), true),
        (json!({"session": "drawn", "flag": 1}), true),
    ] {
        for (paused, answered) in [(false, false), (false, true), (true, false), (true, true)] {
            let rig = Rig::new().await;
            rig.request(1, "drawn", (!paused).then_some(5));
            stands_for(&rig, 1, need.clone());
            if answered {
                rig.answered(1);
            }
            if paused {
                rig.run(Running::Paused);
            }
            rig.report(vec![wrote("drawn", DRAWN)]);
            let (rows, needs) = waits_of(&rig, "drawn").await;
            let case = format!("{need} paused: {paused}, answered: {answered}");
            assert_eq!((rows.len(), needs), (shows.into(), shows), "{case}");
        }
    }
}

/// A real session that ended its turn on a question, as Claude Code 2.1.358 listed it and wrote its
/// `state.json`; only its paths and what it was told are left out.
fn recorded() -> SessionInfo {
    const LISTED: &str = r#"[{"pid":23496,"id":"37622928","cwd":"/w/shop","kind":"background",
        "startedAt":1798827037277,"sessionId":"37622928-0b10-4456-ac6b-317d29cf4056","name":"banners",
        "status":"idle","state":"blocked"}]"#;
    const JOB: &str = r#"{"state":"blocked","detail":"Which of the three banners goes on the start page?",
        "tempo":"blocked","inFlight":{"tasks":0,"queued":0,"kinds":[],"drainableMonitors":0},"tokens":41,
        "needs":"Which of the three banners goes on the start page?",
        "needsAsk":{"id":"005d5605-3eba-485c-8f6a-f2ea4c839245",
            "text":"Which of the three banners goes on the start page?"},
        "output":null,"children":null,"linkScanOffset":122917,"template":"bg",
        "respawnFlags":["--name","banners","--model","haiku"],"name":"banners","nameSource":"user",
        "sessionId":"37622928-0b10-4456-ac6b-317d29cf4056",
        "resumeSessionId":"37622928-0b10-4456-ac6b-317d29cf4056","daemonShort":"37622928",
        "cliVersion":"2.1.358","cwd":"/w/shop","backend":"daemon",
        "createdAt":"2027-01-01T18:10:36.235Z","updatedAt":"2027-01-01T18:10:38.287Z",
        "firstTerminalAt":null}"#;
    let dir = tempfile::tempdir().unwrap();
    let job = dir.path().join("jobs/37622928");
    std::fs::create_dir_all(&job).unwrap();
    std::fs::write(job.join("state.json"), JOB).unwrap();
    let mut all = crate::fleet::claude::list::parse_agents(LISTED, dir.path()).unwrap();
    // What its machine adds.
    SessionInfo {
        profile: Some("claude".into()),
        project: "o/shop".into(),
        ..all.remove(0)
    }
}

/// From what a real session reports to what the owner sees, before and after their answer.
#[tokio::test]
async fn a_real_session_that_asks_in_its_text_asks_once() {
    let real = recorded();
    let id = real.session_id.clone();
    let asks = real.needs.clone().unwrap();
    for paused in [false, true] {
        let rig = Rig::new().await;
        rig.request(1, &id, (!paused).then_some(5));
        if paused {
            rig.run(Running::Paused);
        }
        rig.report(vec![real.clone()]);
        assert_eq!(waits_of(&rig, &id).await, (vec![asks.clone()], true));
        // The assistant asks it, and the owner answers there.
        let need = json!({"session": id, "text": mark(&asks)});
        stands_for(&rig, crate::util::now_ms(), need);
        assert_eq!(waits_of(&rig, &id).await, (vec![], false), "asked");
        rig.answered(1);
        rig.report(vec![real.clone()]);
        assert_eq!(waits_of(&rig, &id).await, (vec![], false), "answered");
    }
}

/// Only that one need stands there: whatever comes up after it, and all where nobody reads the answer, shows.
#[tokio::test]
async fn what_the_question_does_not_stand_for_shows() {
    let of = |id: &str| json!({"session": id, "text": mark(DRAWN)});
    let new = || async {
        let rig = Rig::new().await;
        rig.request(1, "drawn", Some(5));
        stands_for(&rig, 1, of("drawn"));
        rig.answered(1);
        rig.report(vec![wrote("drawn", DRAWN)]);
        assert!(!waits_of(&rig, "drawn").await.1);
        rig
    };
    // Another question, and the same words again after it went on.
    let rig = new().await;
    rig.report(vec![wrote("drawn", "say which database")]);
    assert!(waits_of(&rig, "drawn").await.1);
    let rig = new().await;
    rig.report(vec![working("drawn")]);
    rig.report(vec![wrote("drawn", DRAWN)]);
    assert!(waits_of(&rig, "drawn").await.1);
    // A dialog and a permission prompt.
    for s in [at_dialog("drawn", "t1"), at_prompt("drawn")] {
        let rig = new().await;
        rig.report(vec![s]);
        assert!(waits_of(&rig, "drawn").await.1);
    }
    // The question was taken back.
    let rig = new().await;
    rig.change(|_, l| l.questions.get_mut(&1).unwrap().settled_at = Some(9));
    assert!(waits_of(&rig, "drawn").await.1);
    // Somebody stopped the assistant.
    let rig = new().await;
    let lead = SessionInfo {
        status: None,
        ..session(LEAD, SessionState::Stopped)
    };
    rig.report(vec![wrote("drawn", DRAWN), lead]);
    assert!(waits_of(&rig, "drawn").await.1);
    // A session that the assistant has no say over: of another project, and never on a request.
    let rig = Rig::new().await;
    stands_for(&rig, 1, of("far"));
    let far = SessionInfo {
        project: "o/other".into(),
        ..wrote("far", DRAWN)
    };
    rig.report(vec![far.clone()]);
    assert!(waits_of(&rig, "far").await.1);
    // Once it was on one it has.
    rig.request(1, "far", Some(5));
    assert!(!waits_of(&rig, "far").await.1);
    // Nor one of another profile, whoever was on what.
    let far = SessionInfo {
        profile: Some("other".into()),
        ..far
    };
    rig.report(vec![far]);
    assert!(waits_of(&rig, "far").await.1);
}

/// What came up after it is new, also where this server didn't see it begin.
#[tokio::test]
async fn a_restart_hides_no_question_that_came_after() {
    let rig = Rig::new().await;
    rig.request(1, "drawn", Some(5));
    let need = json!({"session": "drawn", "text": mark(DRAWN)});
    stands_for(&rig, crate::util::now_ms() + 60_000, need);
    rig.answered(1);
    rig.report(vec![wrote("drawn", DRAWN)]);
    assert!(!waits_of(&rig, "drawn").await.1);
    let rig = rig.restarted();
    rig.report(vec![wrote("drawn", DRAWN)]);
    assert!(
        !waits_of(&rig, "drawn").await.1,
        "it still waits with that one"
    );
    rig.report(vec![working("drawn")]);
    waits_of(&rig, "drawn").await;
    rig.report(vec![wrote("drawn", DRAWN)]);
    assert!(waits_of(&rig, "drawn").await.1);
    let rig = rig.restarted();
    rig.report(vec![wrote("drawn", DRAWN)]);
    assert!(waits_of(&rig, "drawn").await.1, "after the restart");
}

/// A flag stands on the list only where the question is for that very flag.
#[tokio::test]
async fn a_flag_that_is_asked_on_the_list_stands_there() {
    const LOOK: &str = "Look at the pictures";
    for (its, answered) in [(true, false), (true, true), (false, false), (false, true)] {
        let rig = Rig::new().await;
        rig.request(1, "draws", None);
        rig.report(vec![working("draws")]);
        rig.state.raise_flag("draws", LOOK, false).unwrap();
        let since = rig.state.registry().needs_you("draws").unwrap().since;
        let flag = if its { since } else { since - 1 };
        stands_for(&rig, 1, json!({"session": "draws", "flag": flag}));
        if answered {
            rig.answered(1);
        }
        let (rows, needs) = waits_of(&rig, "draws").await;
        let case = format!("its: {its}, answered: {answered}");
        assert_eq!((rows.len(), needs), ((!its).into(), !its), "{case}");
        let lists = crate::fleet::server::lists::asking::see(&rig.state).await;
        let snap = rig.state.registry().snapshot(Instant::now());
        let alerts = items(&lists[0], &snap, Instant::now()).len();
        let all = usize::from(!its) + usize::from(!answered);
        assert_eq!(alerts, all, "{case}");
        // Another one.
        tokio::time::sleep(Duration::from_millis(5)).await;
        rig.state.raise_flag("draws", "Plug it in", false).unwrap();
        assert!(waits_of(&rig, "draws").await.1, "{case}");
    }
}

/// The same flag again is the same need while it is asked, and a new one once that was answered, whatever this
/// server saw of it until then.
#[tokio::test]
async fn a_flag_raised_again_after_the_answer_shows() {
    const LOOK: &str = "Look at the pictures";
    for (answered, stopped, restarts) in [
        (false, false, false),
        (true, false, false),
        (true, false, true),
        (true, true, false),
    ] {
        let mut rig = Rig::new().await;
        rig.request(1, "draws", None);
        rig.report(vec![working("draws")]);
        rig.state.raise_flag("draws", LOOK, false).unwrap();
        let since = rig.state.registry().needs_you("draws").unwrap().since;
        stands_for(&rig, 1, json!({"session": "draws", "flag": since}));
        if stopped {
            let lead = SessionInfo {
                status: None,
                ..session(LEAD, SessionState::Stopped)
            };
            rig.report(vec![working("draws"), lead]);
        }
        if answered {
            rig.answered(1);
        }
        if restarts {
            rig = rig.restarted();
        }
        tokio::time::sleep(Duration::from_millis(5)).await;
        // Nobody looked at the lists since.
        rig.state.raise_flag("draws", LOOK, false).unwrap();
        rig.report(vec![working("draws")]);
        let case = format!("answered: {answered}, stopped: {stopped}, restarts: {restarts}");
        assert_eq!(waits_of(&rig, "draws").await.1, answered, "{case}");
    }
}
