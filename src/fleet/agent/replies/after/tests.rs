use std::sync::{Arc, Mutex};

use serde_json::{json, Value};
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

use super::super::super::dialogs::tests::Rig;
use super::super::{DOUBT_MS, FILE, HUNG_MS};
use super::*;
use crate::fleet::claude::chain::sample as b;
use crate::fleet::claude::lock;

const ASKS: &str = "Shall I merge #12?";
const SAID: &str = "I looked at it.\n\nShall I merge #12?\n\n- Merge now\n- Wait";
const YES: &str = "You asked: “Shall I merge #12?”\n\nYes";

/// What the background service does with a reply.
#[derive(Clone, Copy, PartialEq)]
enum Does {
    /// Gives it to the session, which shows it.
    Gives,
    /// The same, and never says so.
    GivesAndHangsUp,
    HangsUp,
    Says(&'static str),
    /// Has another key by now, and then gives it.
    ChangesKey,
}

/// A session that asked in its text and waits, with its process and its background service.
struct Asked {
    rig: Rig,
    cli: ClaudeCli,
    fleet: tempfile::TempDir,
    does: Arc<Mutex<Does>>,
    /// Whether the service says that it runs the session.
    alive: Arc<Mutex<Value>>,
    /// What each reply said.
    given: Arc<Mutex<Vec<String>>>,
    /// Runs when the service is asked whether it runs the session.
    meanwhile: Arc<Mutex<Option<Value>>>,
}

fn queued(text: &str) -> Value {
    json!({"type": "queue-operation", "operation": "enqueue", "content": text,
           "timestamp": now()})
}

fn now() -> String {
    let fmt = &time::format_description::well_known::Rfc3339;
    time::OffsetDateTime::now_utc().format(fmt).unwrap()
}

fn append(path: &Path, row: &Value) {
    use std::io::Write;
    let mut f = std::fs::File::options().append(true).open(path).unwrap();
    writeln!(f, "{row}").unwrap();
}

impl Asked {
    async fn new() -> Asked {
        let rig = Rig::new(true).await;
        rig.row(b::prompt(1, None, "Look at #12"));
        rig.row(b::text(2, 1, "m1", SAID));
        rig.row(b::system(3, 2, "turn_duration"));
        let fleet = tempfile::tempdir().unwrap();
        let sock = fleet.path().join("c.sock");
        let mut cli = rig.profiles.all()[1].cli.clone();
        cli.set_control_socket(sock.clone());
        let a = Asked {
            cli,
            fleet,
            does: Arc::new(Mutex::new(Does::Gives)),
            alive: Arc::new(Mutex::new(
                json!({"ok": true, "present": true, "alive": true}),
            )),
            given: Arc::default(),
            meanwhile: Arc::default(),
            rig,
        };
        a.status(json!("idle"));
        a.serve(&sock);
        a
    }

    fn serve(&self, sock: &Path) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let (does, alive) = (self.does.clone(), self.alive.clone());
        let (given, meanwhile) = (self.given.clone(), self.meanwhile.clone());
        let transcript = self.rig.transcript.clone();
        let key = self.config().join("daemon/control.key");
        tokio::spawn(async move {
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let _ = BufReader::new(read).read_line(&mut line).await;
                let asked: Value = serde_json::from_str(&line).unwrap();
                let says = if asked["op"] == "reply" {
                    let text = asked["text"].as_str().unwrap().to_owned();
                    let now = *does.lock().unwrap();
                    given.lock().unwrap().push(text.clone());
                    if matches!(now, Does::Gives | Does::GivesAndHangsUp) {
                        append(&transcript, &queued(&text));
                    }
                    match now {
                        Does::Gives => json!({"ok": true}),
                        Does::ChangesKey => {
                            std::fs::create_dir_all(key.parent().unwrap()).unwrap();
                            std::fs::write(&key, "another").unwrap();
                            *does.lock().unwrap() = Does::Gives;
                            json!({"ok": false, "code": "EAUTH"})
                        }
                        Does::Says(code) => json!({"ok": false, "code": code}),
                        _ => continue,
                    }
                } else {
                    if let Some(row) = meanwhile.lock().unwrap().take() {
                        append(&transcript, &row);
                    }
                    alive.lock().unwrap().clone()
                };
                let _ = write.write_all(format!("{says}\n").as_bytes()).await;
            }
        });
    }

    fn config(&self) -> std::path::PathBuf {
        self.rig.state_file().ancestors().nth(3).unwrap().to_owned()
    }

    fn process(&self) -> std::path::PathBuf {
        let file = format!("sessions/{}.json", std::process::id());
        self.config().join(file)
    }

    fn status(&self, status: Value) {
        std::fs::create_dir_all(self.config().join("sessions")).unwrap();
        self.runs(&self.rig.sid, status);
    }

    /// Its process says that it runs the conversation `id`.
    fn runs(&self, id: &str, status: Value) {
        let v = json!({"jobId": "job1", "sessionId": id, "status": status});
        std::fs::write(self.process(), v.to_string()).unwrap();
    }

    fn state(&self, k: &str, v: Value) {
        let state = json!({"sessionId": self.rig.sid, k: v});
        std::fs::write(self.rig.state_file(), state.to_string()).unwrap();
    }

    fn does(&self, does: Does) {
        *self.does.lock().unwrap() = does;
    }

    async fn answer(&self, id: &str, answer: DialogAnswer, ago: Option<u64>) -> CommandResult {
        let line = answer.question.clone();
        let after = After { id: b::u(2), line };
        self.answer_to(id, &after, &answer, ago).await
    }

    async fn answer_to(
        &self,
        id: &str,
        after: &After,
        answer: &DialogAnswer,
        ago: Option<u64>,
    ) -> CommandResult {
        let following = Following {
            cli: &self.cli,
            dialogs: self.rig.profiles.dialogs(),
            prompts: self.rig.profiles.prompts(),
            session: &self.rig.sid,
            after,
            answer,
        };
        following.deliver(self.fleet.path(), id, ago).await
    }

    async fn yes(&self, id: &str, ago: Option<u64>) -> CommandResult {
        self.answer(id, picked("Yes"), ago).await
    }

    fn given(&self) -> Vec<String> {
        self.given.lock().unwrap().clone()
    }

    /// Nothing went to it, now or for later.
    fn nothing(&self, what: &str) {
        assert_eq!(self.given(), Vec::<String>::new(), "{what}");
        let state = std::fs::read_to_string(self.rig.state_file()).unwrap();
        assert!(!state.contains("You asked"), "{what}: {state}");
    }

    fn key(&self) -> String {
        format!(":after-{}-{}", self.rig.sid, b::u(2))
    }

    /// The try before ended that long ago.
    fn ended(&self, ago: u64) {
        let book = Replies::new(self.fleet.path());
        let t = book.get(&self.key()).unwrap();
        let at = now_ms() - ago;
        let (ended, last) = (Some(at), at);
        let t = Tried {
            at,
            last,
            ended,
            ..t
        };
        book.put(&self.key(), t).unwrap();
    }
}

fn picked(label: &str) -> DialogAnswer {
    DialogAnswer {
        question: ASKS.into(),
        picked: vec![label.into()],
        ..DialogAnswer::default()
    }
}

fn is(r: &CommandResult, why: &str) -> bool {
    !r.ok && r.error.as_deref().is_some_and(|e| e.starts_with(why))
}

#[tokio::test]
async fn an_answer_is_the_sessions_next_message_once() {
    let a = Asked::new().await;
    let r = a.yes("a", None).await;
    assert!(r.ok, "{r:?}");
    assert_eq!(a.given(), [YES]);
    // Sent again as nobody heard of it, and by another view, which may say the same.
    assert!(a.yes("a", Some(900)).await.ok);
    for (id, label) in [("b", "Yes"), ("b", "No"), ("a", "No")] {
        let r = a.answer(id, picked(label), Some(5)).await;
        assert!(is(&r, ANSWERED_FIRST), "{id} {label}: {r:?}");
    }
    assert_eq!(a.given().len(), 1);
    let file = std::fs::read_to_string(a.fleet.path().join(FILE)).unwrap();
    assert!(!file.contains("merge") && !file.contains("Yes"), "{file}");
}

#[tokio::test]
async fn typed_words_go_as_they_are() {
    let a = Asked::new().await;
    a.status(json!("shell"));
    let mut words = picked("");
    words.picked.clear();
    words.words = Some("Yes, but squash it.\nAnd tell #general.".into());
    assert!(a.answer("a", words, None).await.ok);
    assert_eq!(
        a.given(),
        ["You asked: “Shall I merge #12?”\n\nYes, but squash it.\nAnd tell #general."]
    );
}

#[tokio::test]
async fn two_views_at_once_give_one_answer() {
    let a = Asked::new().await;
    let (x, y) = tokio::join!(
        a.answer("x", picked("Yes"), None),
        a.answer("y", picked("No"), None)
    );
    assert!(x.ok != y.ok, "{x:?} {y:?}");
    let other = if x.ok { &y } else { &x };
    assert!(is(other, ANSWERED_FIRST), "{other:?}");
    assert_eq!(a.given().len(), 1);
}

/// Whatever its id, while another one to that message is on its way.
#[tokio::test]
async fn an_answer_waits_for_its_turn_by_the_message() {
    let a = Asked::new().await;
    let turn = Replies::new(a.fleet.path()).turn(&a.key()).await;
    let (first, again) = tokio::join!(a.yes("a", None), a.yes("b", Some(5)));
    assert!(is(&first, NOT_NOW), "{first:?}");
    assert!(is(&again, ANSWER_UNSURE), "{again:?}");
    a.nothing("not its turn");
    drop(turn);
    assert!(a.yes("a", Some(5)).await.ok);
}

/// What only [`after::fits`] says is tested there: here that it is asked, also on a repeat.
#[tokio::test]
async fn an_answer_that_does_not_fit_the_message_goes_nowhere() {
    let a = Asked::new().await;
    for ago in [None, Some(5)] {
        let r = a.answer("a", picked("Merge it all"), ago).await;
        assert!(is(&r, NOT_AS_SHOWN), "{ago:?}: {r:?}");
        let mut other = picked("Yes");
        other.question = "Shall I merge #13?".into();
        let r = a.answer("a", other, ago).await;
        assert!(is(&r, NOT_AS_SHOWN), "{ago:?}: {r:?}");
    }
    a.nothing("unfit");
    // The right one still goes.
    assert!(a.answer("a", picked("Merge now"), Some(9)).await.ok);
}

/// Whoever it was: the owner, another session, a schedule, or a prompt in the queue.
#[tokio::test]
async fn nothing_goes_once_anything_else_came_in() {
    let mut peer = b::prompt(4, Some(3), "Go on");
    peer["origin"] = json!({"kind": "peer"});
    let mut schedule = b::prompt(4, Some(3), "Every hour");
    (schedule["isMeta"], schedule["origin"]) = (json!(true), json!({"kind": "cron"}));
    for row in [
        b::prompt(4, Some(3), "No"),
        peer,
        schedule,
        b::system(4, 3, "scheduled_task_fire"),
        queued("later"),
        b::text(4, 3, "m2", "Next."),
        b::tool_use(4, 3, "m1", "t1"),
    ] {
        let a = Asked::new().await;
        a.rig.row(row.clone());
        for ago in [None, Some(5)] {
            let r = a.yes("a", ago).await;
            assert!(is(&r, MOVED_ON), "{row}: {r:?}");
        }
        a.nothing(&row.to_string());
        // And when it comes while the answer is on its way.
        let a = Asked::new().await;
        *a.meanwhile.lock().unwrap() = Some(row.clone());
        let r = a.yes("a", None).await;
        assert!(is(&r, MOVED_ON), "{row}: {r:?}");
        a.nothing(&row.to_string());
    }
    // Another message is the last one, or it was rewound.
    let a = Asked::new().await;
    let after = After {
        id: b::u(9),
        line: ASKS.into(),
    };
    let r = a.answer_to("a", &after, &picked("Yes"), None).await;
    assert!(is(&r, MOVED_ON), "{r:?}");
    a.nothing("another");
}

#[tokio::test]
async fn nothing_goes_to_a_session_that_does_not_wait() {
    type Now = fn(&Asked);
    let busy: [(&str, Now); 9] = [
        ("busy", |a| a.status(json!("busy"))),
        ("a prompt", |a| a.status(json!("waiting"))),
        ("unknown", |a| a.status(Value::Null)),
        ("a dialog", |a| a.state("needs", json!("answer: Go?"))),
        ("a queued prompt", |a| {
            a.state("queuedPrompt", json!("carry on"))
        }),
        ("a queue", |a| a.state("inFlight", json!({"queued": 1}))),
        ("a reply just now", |a| {
            crate::fleet::claude::model::note_reply(&a.rig.sid);
        }),
        ("a move", |a| {
            lock::set_moving(&a.rig.sid, "m2");
            lock::set_move_stopped(&a.rig.sid);
        }),
        ("not taking any yet", |a| a.does(Does::Says("ENOREPLY"))),
    ];
    for (what, make) in busy {
        let a = Asked::new().await;
        make(&a);
        for ago in [None, Some(5)] {
            let r = a.yes("a", ago).await;
            assert!(is(&r, NOT_NOW), "{what}: {r:?}");
        }
        if what != "not taking any yet" {
            a.nothing(what);
        }
        lock::clear_moving(&a.rig.sid);
    }
}

#[tokio::test]
async fn nothing_goes_while_the_session_restarts() {
    let a = Asked::new().await;
    let restarts = lock::restarting(&a.rig.sid);
    assert!(is(&a.yes("a", None).await, NOT_NOW));
    a.nothing("a restart");
    drop(restarts);
    assert!(a.yes("a", Some(5)).await.ok);
}

#[tokio::test]
async fn a_hook_that_waits_for_an_answer_keeps_others_out() {
    let a = Asked::new().await;
    // A dialog that isn't in the transcript, and only its hook tells of.
    let questions = json!([{"question": "Which?", "options": [{"label": "A"}, {"label": "B"}]}]);
    a.rig.waits_unwritten(&questions);
    let mut input = a.rig.input();
    input["tool_input"]["questions"] = questions;
    let _c = a.rig.hook(&input).await;
    super::super::super::dialogs::tests::until(|| a.rig.marked().is_some()).await;
    let held = a.rig.profiles.dialogs().any(&a.rig.sid);
    assert!(held && !a.rig.profiles.dialogs().any("another"));
    a.state("needs", json!(""));
    let r = a.yes("a", None).await;
    assert!(is(&r, NOT_NOW), "{r:?}");
    a.nothing("a hook");
}

#[tokio::test]
async fn a_session_that_does_not_run_is_not_started() {
    type Now = fn(&Asked);
    let stopped: [(&str, Now); 5] = [
        ("no process", |a| {
            std::fs::remove_file(a.process()).unwrap();
        }),
        ("not by its service", |a| {
            *a.alive.lock().unwrap() = json!({"ok": true, "present": false, "alive": false});
        }),
        ("nobody can say", |a| {
            *a.alive.lock().unwrap() = json!({"ok": true});
        }),
        ("no service", |a| {
            std::fs::remove_file(a.fleet.path().join("c.sock")).unwrap();
        }),
        ("no job", |a| {
            std::fs::remove_file(a.rig.state_file()).unwrap();
        }),
    ];
    for (what, make) in stopped {
        let a = Asked::new().await;
        make(&a);
        let r = a.yes("a", None).await;
        assert!(is(&r, NOT_AS_SHOWN), "{what}: {r:?}");
        assert!(a.given().is_empty(), "{what}");
    }
    // Its process ends just then, or Claude Code takes nothing.
    for code in ["ENOJOB", "ERESPAWNING", "ENEW", "EAUTH"] {
        let a = Asked::new().await;
        a.does(Does::Says(code));
        let r = a.yes("a", None).await;
        assert!(is(&r, NOT_AS_SHOWN), "{code}: {r:?}");
        assert_eq!(a.given().len(), 1);
        let state = std::fs::read_to_string(a.rig.state_file()).unwrap();
        assert!(!state.contains("You asked"), "{state}");
    }
}

#[tokio::test]
async fn an_answer_goes_with_the_services_new_key() {
    let a = Asked::new().await;
    a.does(Does::ChangesKey);
    assert!(a.yes("a", None).await.ok);
    assert_eq!(a.given().len(), 2);
}

/// Right after a `/clear` the job's file may still name the conversation from before, where the question
/// is the last thing said for ever.
#[tokio::test]
async fn nothing_goes_by_a_conversation_that_the_process_does_not_run() {
    let a = Asked::new().await;
    a.state("linkScanPath", json!(a.rig.transcript));
    a.runs("bbbbbbbb-0000-4000-8000-000000000002", json!("idle"));
    assert!(is(&a.yes("a", None).await, NOT_NOW));
    std::fs::write(a.process(), r#"{"jobId": "job1", "status": "idle"}"#).unwrap();
    assert!(is(&a.yes("a", None).await, NOT_NOW), "nobody can say");
    a.nothing("cleared");
    a.runs(&a.rig.sid, json!("idle"));
    assert!(a.yes("a", Some(5)).await.ok);
}

/// The session runs another conversation since (`/clear`, a compaction), whose transcript can't tell.
#[tokio::test]
async fn an_answer_that_cannot_be_looked_for_is_given_up_after_a_while() {
    // Tried here.
    let a = Asked::new().await;
    a.does(Does::HangsUp);
    assert!(is(&a.yes("a", None).await, ANSWER_UNSURE));
    std::fs::write(&a.rig.transcript, "").unwrap();
    a.rig.row(b::text(8, 7, "m8", "Hello."));
    a.ended(HUNG_MS - 60_000);
    assert!(is(&a.yes("a", Some(9)).await, ANSWER_UNSURE));
    a.ended(HUNG_MS + 1);
    assert!(is(&a.yes("a", Some(9)).await, MOVED_ON));
    assert_eq!(a.given().len(), 1);
    // And on another machine.
    let a = Asked::new().await;
    std::fs::write(&a.rig.transcript, "").unwrap();
    let r = a.yes("a", Some(HUNG_MS - 60_000)).await;
    assert!(is(&r, ANSWER_UNSURE), "{r:?}");
    let r = a.yes("a", Some(HUNG_MS + 1)).await;
    assert!(is(&r, MOVED_ON), "{r:?}");
    a.nothing("elsewhere");
}

/// The service has it and nobody hears of that.
#[tokio::test]
async fn an_answer_that_arrived_unheard_is_found_on_the_repeat() {
    for goes_on in [false, true] {
        let a = Asked::new().await;
        a.does(Does::GivesAndHangsUp);
        assert!(is(&a.yes("a", None).await, ANSWER_UNSURE));
        a.does(Does::Gives);
        if goes_on {
            a.rig.row(b::prompt(4, Some(3), YES));
            a.rig.row(b::text(5, 4, "m2", "Merged."));
        }
        // Another view asks first, and hears whose it was.
        let r = a.answer("b", picked("No"), None).await;
        assert!(is(&r, ANSWERED_FIRST), "{goes_on}: {r:?}");
        assert!(a.yes("a", Some(900)).await.ok);
        assert_eq!(a.given().len(), 1);
    }
}

#[tokio::test]
async fn nobody_is_told_that_nothing_arrived_before_that_is_known() {
    let a = Asked::new().await;
    a.does(Does::HangsUp);
    assert!(is(&a.yes("a", None).await, ANSWER_UNSURE));
    a.does(Does::Gives);
    // The service may still have it, for this view and any other.
    for id in ["a", "b", "a"] {
        let r = a.yes(id, Some(900)).await;
        assert!(is(&r, ANSWER_UNSURE), "{id}: {r:?}");
    }
    assert_eq!(a.given().len(), 1);
    // Nor once the message is over, as long as nothing says that the service is past it.
    a.rig.row(
        json!({"type": "user", "uuid": b::u(4), "parentUuid": b::u(3),
        "origin": {"kind": "human"}, "message": {"content": "No"}}),
    );
    assert!(is(&a.yes("a", Some(900)).await, ANSWER_UNSURE));
    // It took something after it.
    tokio::time::sleep(Duration::from_millis(3)).await;
    a.rig.row(queued("No"));
    let r = a.yes("a", Some(900)).await;
    assert!(is(&r, MOVED_ON), "{r:?}");
    assert_eq!(a.given().len(), 1);
}

/// What the service took may show in the session a little later.
#[tokio::test]
async fn an_answer_is_not_given_up_right_after_its_try() {
    let a = Asked::new().await;
    a.does(Does::HangsUp);
    assert!(is(&a.yes("a", None).await, ANSWER_UNSURE));
    let ended = Replies::new(a.fleet.path()).get(&a.key()).unwrap().ended;
    tokio::time::sleep(Duration::from_millis(3)).await;
    a.rig.row(queued("No"));
    assert!(is(&a.yes("a", Some(9)).await, MOVED_ON));
    assert!(now_ms() >= ended.unwrap() + SETTLE_MS);
}

#[tokio::test]
async fn one_that_surely_never_arrived_goes_again() {
    let a = Asked::new().await;
    a.does(Does::HangsUp);
    assert!(is(&a.yes("a", None).await, ANSWER_UNSURE));
    a.ended(HUNG_MS + 1);
    a.does(Does::Gives);
    // Also another view's.
    assert!(a.answer("b", picked("No"), None).await.ok);
    assert!(is(&a.yes("a", Some(900)).await, ANSWERED_FIRST));
    assert_eq!(a.given().len(), 2);
}

/// The session was moved here since: its transcript came along, the notes did not.
#[tokio::test]
async fn an_answer_from_another_machine_is_looked_for() {
    let a = Asked::new().await;
    a.rig.row(queued(YES));
    assert!(is(&a.yes("a", None).await, MOVED_ON), "never sent");
    let r = a.yes("b", Some(DOUBT_MS)).await;
    assert!(r.ok, "{r:?}");
    a.nothing("it was there");
    // It never got there.
    let a = Asked::new().await;
    assert!(a.yes("a", Some(900)).await.ok);
    assert_eq!(a.given(), [YES]);
    // Nobody can tell.
    let a = Asked::new().await;
    std::fs::write(&a.rig.transcript, "").unwrap();
    assert!(is(&a.yes("a", Some(900)).await, ANSWER_UNSURE));
    assert!(is(&a.yes("b", None).await, MOVED_ON));
    a.nothing("no transcript");
}

#[tokio::test]
async fn an_answer_without_a_note_does_not_go() {
    let a = Asked::new().await;
    std::fs::create_dir(a.fleet.path().join(FILE)).unwrap();
    assert!(is(&a.yes("a", None).await, NOT_NOW));
    a.nothing("no note");
}

/// Two agents run for a moment while one takes over: each has its own turns.
#[test]
fn a_note_that_changed_meanwhile_is_not_overwritten() {
    let d = tempfile::tempdir().unwrap();
    let book = Replies::new(d.path());
    let t = Tried::new("a", "s1", "x", now_ms());
    assert!(book.put_if("a", t.clone(), |t| t.is_none()).unwrap());
    let other = Tried {
        given: true,
        ..t.clone()
    };
    assert!(!book
        .put_if("a", other.clone(), |t| t == Some(&other))
        .unwrap());
    assert_eq!(book.get("a"), Some(t));
}

/// What a view is shown of the message is what its answer is held against.
#[tokio::test]
async fn a_peek_tells_the_message_that_can_be_answered() {
    let a = Asked::new().await;
    let last = a.cli.peek(&a.rig.sid, 1).await.unwrap().last.unwrap();
    assert_eq!((last.id, &*last.text), (b::u(2), SAID));
    a.rig
        .row(b::text(4, 3, "m2", "The key is xoxb-FAKE-0000-abc"));
    let last = a.cli.peek(&a.rig.sid, 1).await.unwrap().last.unwrap();
    assert_eq!((last.id, &*last.text), (b::u(4), "The key is xoxb-•••"));
    // Rewound: the one before is the last again.
    a.rig.row(b::prompt(5, Some(2), "Go on"));
    let last = a.cli.peek(&a.rig.sid, 1).await.unwrap().last.unwrap();
    assert_eq!(last.id, b::u(2));
    std::fs::write(&a.rig.transcript, "").unwrap();
    assert_eq!(a.cli.peek(&a.rig.sid, 1).await.unwrap().last, None);
}
