use std::sync::Arc;

use serde_json::Value;

use super::super::asks::EARLY;
use super::super::fake::{fake_fcm, register_phone_with, FakeFcm};
use super::super::{news, PushPrefs};
use super::*;
use crate::config::PushCfg;
use crate::fleet::proto::{
    MachineReport, SessionBoard, SessionInfo, SessionState, SessionStatus, ShellWait,
};
use crate::fleet::server::auth::FleetAuth;
use crate::fleet::server::{FleetState, Settings};

/// The session whose flag says that the push loop runs.
const FIRST: &str = "first";
const PLUG: &str = "Plug in your iPhone";

/// A fleet server that keeps its `fleet.db`, and a phone that pushes reach.
struct Rig {
    state: Arc<FleetState>,
    fake: FakeFcm,
    dir: Arc<tempfile::TempDir>,
}

fn open(dir: &Path, fake: &FakeFcm) -> Arc<FleetState> {
    let db = dir.join("fleet.db");
    let auth = FleetAuth::open(&db).unwrap();
    let prefs = PushPrefs {
        draws: true,
        clears: true,
        ..PushPrefs::default()
    };
    register_phone_with(&auth, Some(&prefs));
    let push = PushCfg {
        min_interval: Duration::ZERO,
        idle_after: Duration::ZERO,
        ..fake.cfg(dir)
    };
    let settings = Settings {
        push,
        fleet_db: Some(db),
        known_dir: Some(dir.to_owned()),
        ..Settings::default()
    };
    FleetState::new(auth, settings)
}

fn working(id: &str) -> SessionInfo {
    SessionInfo {
        session_id: id.into(),
        name: id.into(),
        state: SessionState::Working,
        status: Some(SessionStatus::Busy),
        ..SessionInfo::default()
    }
}

fn done(id: &str) -> SessionInfo {
    SessionInfo {
        state: SessionState::Done,
        status: Some(SessionStatus::Idle),
        ..working(id)
    }
}

/// At a question dialog.
fn asks(id: &str) -> SessionInfo {
    SessionInfo {
        needs: Some("answer: Which colour? (Red · Blue)".into()),
        status: Some(SessionStatus::Waiting),
        dialog: Some(format!("call-{id}")),
        state: SessionState::Blocked,
        ..working(id)
    }
}

/// At work, with a script that waits for its owner.
fn script_waits(id: &str) -> SessionInfo {
    let wait = ShellWait {
        shell_id: "b1".into(),
        what: PLUG.into(),
        since: 1,
        ..ShellWait::default()
    };
    SessionInfo {
        shell_waits: vec![wait],
        ..working(id)
    }
}

/// At work, with a question on its board.
fn on_board(id: &str, live: bool) -> SessionInfo {
    board(id, live, 1)
}

/// At work, with a board on which `waiting` questions are open.
fn on_board_with(id: &str, waiting: u32) -> SessionInfo {
    board(id, true, waiting)
}

fn board(id: &str, live: bool, waiting: u32) -> SessionInfo {
    let board = SessionBoard {
        live,
        waiting,
        version: "v1".into(),
        ..SessionBoard::default()
    };
    SessionInfo {
        board: Some(board),
        ..working(id)
    }
}

impl Rig {
    /// With sessions `ids` at work.
    async fn new(ids: &[&str]) -> Rig {
        let fake = fake_fcm().await;
        let dir = Arc::new(tempfile::tempdir().unwrap());
        let state = open(dir.path(), &fake);
        let rig = Rig { state, fake, dir };
        let all = ids.iter().chain(&[FIRST]);
        rig.report(all.map(|id| working(id)).collect());
        rig.state.start_push();
        // What a machine says first is no news, so the push loop has to have seen it: once it told of this.
        rig.flag(FIRST);
        rig.fake.wait_for(1).await;
        rig.settle(FIRST);
        rig.fake.wait_for(2).await;
        rig
    }

    /// The next server on the same `fleet.db`, which no machine has reported to yet.
    async fn restarted(self) -> Rig {
        self.updated(|_| {}).await
    }

    /// [`Rig::restarted`], with `between` the two servers.
    async fn updated(self, between: impl FnOnce(&Connection)) -> Rig {
        let Rig { state, fake, dir } = self;
        drop(state);
        // Until its push loop has seen that.
        tokio::time::sleep(Duration::from_millis(1400)).await;
        between(&Connection::open(dir.path().join("fleet.db")).unwrap());
        let state = open(dir.path(), &fake);
        state.start_push();
        Rig { state, fake, dir }
    }

    fn report(&self, sessions: Vec<SessionInfo>) {
        self.report_on("mini-1", sessions, 0);
    }

    /// `machine`, heard from `ago` seconds ago, has `sessions`.
    fn report_on(&self, machine: &str, sessions: Vec<SessionInfo>, ago: u64) {
        let report = MachineReport {
            machine: machine.into(),
            sessions,
            ..MachineReport::default()
        };
        let at = Instant::now() - Duration::from_secs(ago);
        self.state.registry().report(machine, report, at);
        self.state.bump();
    }

    /// What the server saves of its machines now and then: so what they report since is not in it.
    fn save_known(&self) {
        let saved = crate::fleet::server::KnownSaved::default();
        let (_, bytes) = self.state.known_due(&saved, Instant::now()).unwrap();
        let file = self.dir.path().join(crate::fleet::server::KNOWN_FILE);
        std::fs::write(file, bytes).unwrap();
    }

    /// As if the server had started [`EARLY`] ago.
    async fn long_up(&self) {
        let mut sender = self.state.push.sender.as_ref().unwrap().lock().await;
        if let Some((since, _)) = sender.dispatcher.shown.unheard.as_mut() {
            *since -= EARLY;
        }
    }

    fn flag(&self, id: &str) {
        self.state.raise_flag(id, PLUG, false).unwrap();
        self.state.bump();
    }

    fn settle(&self, id: &str) {
        self.state.settle_flag(id).unwrap();
        self.state.bump();
    }

    /// `(session, event)` of each push so far, but for those of [`FIRST`].
    fn sent(&self) -> Vec<(String, String)> {
        let all = self.fake.messages();
        let all = (all.iter())
            .filter(|m| m["data"]["scope"] != "finished" && m["data"]["session"] != FIRST);
        let said = |v: &Value| v.as_str().unwrap_or_default().to_owned();
        all.map(|m| (said(&m["data"]["session"]), said(&m["data"]["event"])))
            .collect()
    }

    /// What was sent, sorted, once it is `n` and no more comes.
    async fn all(&self, n: usize) -> Vec<(String, String)> {
        for _ in 0..500 {
            if self.sent().len() >= n {
                break;
            }
            tokio::time::sleep(Duration::from_millis(20)).await;
        }
        tokio::time::sleep(Duration::from_millis(1500)).await;
        let mut all = self.sent();
        all.sort();
        all
    }
}

fn pushes(all: &[(&str, &str)]) -> Vec<(String, String)> {
    let one = |(s, e): &(&str, &str)| (s.to_string(), e.to_string());
    let mut all: Vec<_> = all.iter().map(one).collect();
    all.sort();
    all
}

const ASKS: &str = "needs_input";
const CLEAR: &str = "clear";

/// A question, a flag and a board that the owner settled while the server was down, or later.
#[tokio::test]
async fn what_is_over_goes_from_the_phone_after_a_restart() {
    let case = |meanwhile: bool| async move {
        let rig = Rig::new(&["asks", "flags", "board"]).await;
        rig.report(vec![
            asks("asks"),
            working("flags"),
            on_board("board", true),
        ]);
        rig.flag("flags");
        let told = [("asks", ASKS), ("flags", ASKS), ("board", ASKS)];
        assert_eq!(rig.all(3).await, pushes(&told));
        let rig = rig.restarted().await;
        if !meanwhile {
            // All of it still holds: nothing goes, and nothing is told again.
            rig.report(vec![
                asks("asks"),
                working("flags"),
                on_board("board", true),
            ]);
            assert_eq!(rig.all(3).await, pushes(&told));
        }
        rig.settle("flags");
        rig.report(vec![
            working("asks"),
            working("flags"),
            on_board_with("board", 0),
        ]);
        let mut all = told.to_vec();
        all.extend(told.map(|(id, _)| (id, CLEAR)));
        assert_eq!(rig.all(6).await, pushes(&all), "meanwhile: {meanwhile}");
    };
    futures_util::future::join_all([false, true].map(case)).await;
}

/// What 1.93.0 leaves in `fleet.db`, word for word: no `push_shown`, but what the owner was told of.
#[tokio::test]
async fn an_update_from_a_server_that_kept_nothing_clears_what_was_up() {
    let rig = Rig::new(&[]).await;
    let rig = rig
        .updated(|db| {
            db.execute_batch("DROP TABLE IF EXISTS push_shown; DELETE FROM push_asks;")
                .unwrap();
            let now = crate::util::now_ms() as i64;
            for what in [
                r#"{"of":"asks","id":"call-asks","words":"23af03f045ac64ab"}"#,
                r#"{"of":"still","id":"call-still","words":"23af03f045ac64ab"}"#,
                r#"{"of":"flags","words":"dc036d9b06eeeaa3"}"#,
                r#"{"of":"away","id":"call-away","words":"23af03f045ac64ab"}"#,
                r#"{"of":"some-list:Q7"}"#,
            ] {
                db.execute(
                    "INSERT INTO push_asks (what, at) VALUES (?1, ?2)",
                    params![what, now],
                )
                .unwrap();
            }
        })
        .await;
    // It is up: nobody heard of its sessions yet.
    assert_eq!(rig.all(0).await, pushes(&[]));
    rig.report_on("mini-2", vec![asks("away")], 60);
    rig.report(vec![working("asks"), asks("still"), working("flags")]);
    let gone = [("asks", CLEAR), ("flags", CLEAR)];
    assert_eq!(rig.all(2).await, pushes(&gone));
    rig.report(vec![working("still")]);
    let gone = [gone[0], gone[1], ("still", CLEAR)];
    assert_eq!(rig.all(3).await, pushes(&gone));
    // Nothing of it comes again with the next restart.
    let rig = rig.restarted().await;
    rig.report(vec![working("still"), working("asks"), working("flags")]);
    assert_eq!(rig.all(3).await, pushes(&gone));
    rig.report_on("mini-2", vec![working("away")], 0);
    let gone = [gone[0], gone[1], gone[2], ("away", CLEAR)];
    assert_eq!(rig.all(4).await, pushes(&gone));
}

/// News and a finish are what the owner should read: they go with no wait of before.
#[tokio::test]
async fn what_took_the_place_of_a_wait_stays_after_a_restart() {
    for older in [false, true] {
        let rig = Rig::new(&["tells", "ends"]).await;
        rig.report(vec![asks("tells"), asks("ends")]);
        rig.all(2).await;
        news(&rig.state, "tells", "The build is green").await;
        rig.report(vec![asks("tells"), working("ends")]);
        rig.all(4).await;
        rig.report(vec![asks("tells"), done("ends")]);
        let all = [
            ("tells", ASKS),
            ("ends", ASKS),
            ("tells", "news"),
            ("ends", CLEAR),
            ("ends", "finished"),
        ];
        assert_eq!(rig.all(5).await, pushes(&all), "older: {older}");
        let without = |db: &Connection| {
            if older {
                // The news waited behind the push of the question, so that is the newer one here.
                db.execute_batch("DROP TABLE push_shown; UPDATE push_asks SET at = at + 600000")
                    .unwrap();
            }
        };
        let rig = rig.updated(without).await;
        rig.report(vec![working("tells"), done("ends")]);
        assert_eq!(rig.all(5).await, pushes(&all), "older: {older}");
    }
}

/// A flag's push told of the board that came right after it too: it goes with the last of both.
#[tokio::test]
async fn a_flag_that_told_of_a_board_stays_until_both_are_over() {
    let rig = Rig::new(&["s0"]).await;
    rig.flag("s0");
    let told = ("s0", ASKS);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.report(vec![on_board("s0", true)]);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    let rig = rig.restarted().await;
    rig.report(vec![on_board("s0", true)]);
    rig.settle("s0");
    assert_eq!(rig.all(1).await, pushes(&[told]), "the board stands");
    rig.report(vec![on_board_with("s0", 0)]);
    assert_eq!(rig.all(2).await, pushes(&[told, ("s0", CLEAR)]));
}

/// Its machine is offline since before the restart, and the owner dismissed the flag.
#[tokio::test]
async fn a_dismissed_flag_goes_though_its_machine_is_offline() {
    let rig = Rig::new(&["s0"]).await;
    rig.flag("s0");
    let told = ("s0", ASKS);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    let rig = rig.restarted().await;
    rig.report_on("mini-1", vec![working("s0")], 60);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.state.dismiss_flag("s0", None).unwrap();
    assert_eq!(rig.all(2).await, pushes(&[told, ("s0", CLEAR)]));
}

/// A board that is being written, or whose machine just woke, is no board that was answered.
#[tokio::test]
async fn a_board_that_is_away_when_the_server_starts_stays() {
    let rig = Rig::new(&["s0"]).await;
    rig.report(vec![on_board("s0", true)]);
    let told = ("s0", ASKS);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    let rig = rig.restarted().await;
    rig.report(vec![on_board("s0", false)]);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.report(vec![on_board("s0", true)]);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.report(vec![on_board_with("s0", 0)]);
    assert_eq!(rig.all(2).await, pushes(&[told, ("s0", CLEAR)]));
}

/// One that no machine lists may still come, but not for ever. It is cleared once, whatever restarts follow.
#[tokio::test]
async fn a_session_that_is_gone_goes_after_a_while_and_once() {
    for older in [false, true] {
        let rig = Rig::new(&["gone", "here"]).await;
        rig.report(vec![asks("gone"), working("here")]);
        let told = ("gone", ASKS);
        assert_eq!(rig.all(1).await, pushes(&[told]));
        let without = |db: &Connection| {
            if older {
                db.execute_batch("DROP TABLE push_shown").unwrap();
            }
        };
        let rig = rig.updated(without).await;
        rig.report(vec![working("here")]);
        assert_eq!(rig.all(1).await, pushes(&[told]), "older: {older}");
        rig.long_up().await;
        let all = pushes(&[told, ("gone", CLEAR)]);
        assert_eq!(rig.all(2).await, all, "older: {older}");
        let rig = rig.restarted().await;
        rig.report(vec![working("here")]);
        let sender = rig.state.push.sender.as_ref().unwrap().lock().await;
        assert_eq!(sender.dispatcher.shown.iter().count(), 0);
    }
}

/// What a newer server wrote is kept until its session is gone.
#[test]
fn each_kind_is_read_as_it_was_written() {
    for (kind, name) in Shown::NAMES {
        assert_eq!((kind.name(), Shown::named(name)), (name, kind));
    }
    assert_eq!(Shown::named("of a later version"), Shown::Other);
}

/// What the server saved of the session is from before its script waited, and says nothing of that.
#[tokio::test]
async fn a_scripts_flag_stays_until_its_machine_says_that_it_is_over() {
    let rig = Rig::new(&["s0"]).await;
    rig.save_known();
    rig.report(vec![script_waits("s0")]);
    let told = ("s0", ASKS);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    let rig = rig.restarted().await;
    let offline = rig.state.snapshot().offline_sessions;
    assert!(offline.iter().any(|s| s.info.session_id == "s0"));
    assert_eq!(rig.all(1).await, pushes(&[told]), "its machine is not back");
    rig.long_up().await;
    assert_eq!(rig.all(1).await, pushes(&[told]), "nor after a while");
    rig.report(vec![script_waits("s0")]);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.report(vec![working("s0")]);
    assert_eq!(rig.all(2).await, pushes(&[told, ("s0", CLEAR)]));
}

/// As without a restart: the push of the question stands for the flag too, and goes with the last of both.
#[tokio::test]
async fn a_flag_raised_after_a_restart_leaves_the_question_there() {
    let rig = Rig::new(&["s0"]).await;
    rig.report(vec![asks("s0")]);
    let told = ("s0", ASKS);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    let rig = rig.restarted().await;
    rig.report(vec![asks("s0")]);
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.flag("s0");
    assert_eq!(rig.all(1).await, pushes(&[told]));
    rig.settle("s0");
    assert_eq!(rig.all(1).await, pushes(&[told]), "the question stands");
    rig.report(vec![working("s0")]);
    assert_eq!(rig.all(2).await, pushes(&[told, ("s0", CLEAR)]));
}

/// Of a phone whose view was revoked nothing is kept.
#[tokio::test]
async fn a_phone_that_is_gone_is_forgotten() {
    let rig = Rig::new(&["s0"]).await;
    let other = |db: &Connection| {
        let row = "INSERT INTO push_shown (token, session, kind) VALUES ('gone', 's0', 'finished')";
        db.execute_batch(row).unwrap();
    };
    let rig = rig.updated(other).await;
    rig.report(vec![working("s0")]);
    assert_eq!(rig.all(0).await, pushes(&[]));
    let db = Connection::open(rig.dir.path().join("fleet.db")).unwrap();
    let left = db.query_row("SELECT COUNT(*) FROM push_shown", [], |r| {
        r.get::<_, i64>(0)
    });
    assert_eq!(left.unwrap(), 0);
}
