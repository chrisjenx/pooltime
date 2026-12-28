//! What became of the replies sent here under an id of their sender's
//! ([`Command::Reply`](crate::fleet::proto::Command)'s `send_id`), so that one sent again is not
//! delivered again: `replies.json` in the fleet folder. It has ids and times, never words.
//!
//! A reply is marked as tried before it goes and as sent once the session has it. One that was
//! only tried (the agent stopped meanwhile, the background service never answered) may have
//! arrived: the session's transcript tells ([`crate::fleet::claude::arrived`]). So does it for one
//! that this file knows nothing of and that was sent before, as its session was on another machine
//! then. Losing the file is therefore no harm.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use tokio::sync::OwnedMutexGuard;

use super::dialogs::Dialogs;
use crate::fleet::claude::actions::{REPLY_DEADLINE, REPLY_QUEUED};
use crate::fleet::claude::reply::REPLY_UNSURE;
use crate::fleet::claude::ClaudeCli;
use crate::fleet::dialog;
use crate::fleet::proto::{PastedImage, ANSWER_UNSURE};
use crate::fsutil::{atomic_write, FileLock};
use crate::util::now_ms;

const FILE: &str = "replies.json";
/// Longer than a view keeps trying.
const KEEP_MS: u64 = 14 * 24 * 60 * 60 * 1000;
const MAX_KEPT: usize = 2_000;

/// How far one reply got.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
pub struct Tried {
    session: String,
    /// When it was first tried, in Unix ms.
    pub at: u64,
    /// When the session had it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
}

/// The replies of the agent whose folder is `dir`.
pub struct Replies {
    dir: PathBuf,
}

/// One id has its turn at a time, in this process.
type Turns = HashMap<(PathBuf, String), Weak<tokio::sync::Mutex<()>>>;
static TURNS: Mutex<Option<Turns>> = Mutex::new(None);

impl Replies {
    pub fn new(fleet_dir: &Path) -> Replies {
        Replies {
            dir: fleet_dir.to_owned(),
        }
    }

    /// Waits until no other request with this id is under way, and keeps the next one waiting
    /// until it is dropped.
    pub async fn turn(&self, id: &str) -> OwnedMutexGuard<()> {
        let turn = {
            let mut all = TURNS.lock().unwrap_or_else(PoisonError::into_inner);
            let all = all.get_or_insert_with(HashMap::new);
            all.retain(|_, t| t.strong_count() > 0);
            let key = (self.dir.clone(), id.to_owned());
            let known = all.get(&key).and_then(Weak::upgrade);
            known.unwrap_or_else(|| {
                let new = Arc::default();
                all.insert(key, Arc::downgrade(&new));
                new
            })
        };
        turn.lock_owned().await
    }

    /// Blocking.
    pub fn get(&self, id: &str) -> Option<Tried> {
        self.read().remove(id)
    }

    /// When the session had its other replies: a row of its transcript from right then is not of
    /// the one with this `id`. Blocking.
    pub fn others(&self, id: &str, session: &str) -> Vec<u64> {
        let all = self.read().into_iter();
        all.filter(|(i, t)| i != id && t.session == session)
            .filter_map(|(_, t)| t.sent)
            .collect()
    }

    /// Mark it as about to go, unless it was before. Blocking.
    pub fn trying(&self, id: &str, session: &str, at: u64) -> anyhow::Result<()> {
        self.change(at, |all| {
            all.entry(id.to_owned()).or_insert_with(|| Tried {
                session: session.to_owned(),
                at,
                sent: None,
            });
        })
    }

    /// The session has it. Blocking.
    pub fn sent(&self, id: &str, session: &str, now: u64) -> anyhow::Result<()> {
        self.change(now, |all| {
            let t = all.entry(id.to_owned()).or_insert_with(|| Tried {
                session: session.to_owned(),
                at: now,
                sent: None,
            });
            t.sent = Some(now);
        })
    }

    /// Nothing of it was delivered. Blocking.
    pub fn forget(&self, id: &str, now: u64) -> anyhow::Result<()> {
        self.change(now, |all| {
            all.remove(id);
        })
    }

    fn read(&self) -> BTreeMap<String, Tried> {
        let text = std::fs::read(self.dir.join(FILE)).unwrap_or_default();
        if text.is_empty() {
            return BTreeMap::new();
        }
        serde_json::from_slice(&text).unwrap_or_else(|e| {
            tracing::warn!("{FILE} can't be read, starting a new one: {e}");
            BTreeMap::new()
        })
    }

    fn change(
        &self,
        now: u64,
        edit: impl FnOnce(&mut BTreeMap<String, Tried>),
    ) -> anyhow::Result<()> {
        let kept = || -> anyhow::Result<()> {
            // Another agent process may run here for a moment, while one takes over.
            let _lock = FileLock::acquire(&self.dir.join("replies.lock"))?;
            let was = self.read();
            let mut all = was.clone();
            edit(&mut all);
            all.retain(|_, t| now.saturating_sub(t.at) < KEEP_MS);
            if all.len() > MAX_KEPT {
                let mut ages: Vec<u64> = all.values().map(|t| t.at).collect();
                ages.sort_unstable();
                let oldest = ages[ages.len() - MAX_KEPT];
                all.retain(|_, t| t.at >= oldest);
            }
            if all != was {
                atomic_write(&self.dir.join(FILE), &serde_json::to_vec(&all)?, 0o600)?;
            }
            Ok(())
        };
        kept().with_context(|| format!("keep {FILE}"))
    }
}

/// How far apart two machines' clocks may be, and how long a view's request may take to get here:
/// a reply first sent to a machine its session has left may show this much earlier.
const SKEW_MS: u64 = 10_000;
/// How long a reply that was tried may take to show in its session.
const SETTLE_MS: u64 = if cfg!(test) { 300 } else { 5_000 };
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });

/// A reply for a session on this machine.
pub struct Outgoing<'a> {
    pub cli: &'a ClaudeCli,
    pub dialogs: &'a Dialogs,
    pub session: &'a str,
    pub text: &'a str,
    pub images: &'a [PastedImage],
    /// As the command's.
    pub dialog: Option<&'a str>,
    /// Where its images are kept.
    pub image_dir: PathBuf,
}

impl Outgoing<'_> {
    /// Deliver it within `budget`: to the hook that waits beside the session's open question, or
    /// else through Claude Code's background service.
    pub async fn deliver(&self, budget: Duration) -> anyhow::Result<()> {
        self.deliver_by(Instant::now() + budget, false).await
    }

    /// `again`: it was tried before, and has not shown in the session.
    async fn deliver_by(&self, until: Instant, again: bool) -> anyhow::Result<()> {
        if self.to_hook(again).await? {
            crate::fleet::claude::model::note_reply(self.session);
            return Ok(());
        }
        let text = super::images::attach(&self.image_dir, self.text, self.images)?;
        let left = until.saturating_duration_since(Instant::now());
        self.cli
            .reply_with(self.session, &text, self.dialog, left)
            .await
    }

    /// Whether a hook took it as the answer to the session's only question. The background
    /// service would answer that too, but not while something else is open in front of it (a
    /// subagent's permission prompt, say): then Claude Code queues the words behind the question,
    /// which goes on waiting for an answer.
    async fn to_hook(&self, again: bool) -> anyhow::Result<bool> {
        if self.text.trim().is_empty() || slash_command(self.text) {
            return Ok(false);
        }
        let asked = self.dialogs.only_question(self.session, self.dialog, again);
        let Some((id, question)) = asked else {
            return Ok(false);
        };
        let Ok(transcript) = self.cli.transcript_file(self.session, None).await else {
            return Ok(false);
        };
        let answers = [dialog::from_text(&question, self.text)];
        let r = self
            .dialogs
            .answer(
                self.session,
                &transcript,
                &id,
                &answers,
                self.images,
                &self.image_dir,
            )
            .await;
        let why = r.error.as_deref().unwrap_or_default();
        tracing::info!(
            session = %self.session,
            outcome = if r.ok { "ok" } else { why },
            "reply to a dialog"
        );
        if why == ANSWER_UNSURE {
            bail!("the session did not confirm the answer; {REPLY_UNSURE}");
        }
        // Otherwise nothing of it was used: it goes as any other.
        Ok(r.ok)
    }

    /// [`Self::deliver`], once for each `id` however often it is asked for. `tried_ago`: it was
    /// sent before, first that many ms ago. Answers what is worth a note, if anything.
    pub async fn deliver_once(
        &self,
        fleet_dir: &Path,
        id: &str,
        tried_ago: Option<u64>,
    ) -> anyhow::Result<Option<String>> {
        let until = Instant::now() + REPLY_DEADLINE;
        let book = Replies::new(fleet_dir);
        let Ok(_turn) = tokio::time::timeout(REPLY_DEADLINE, book.turn(id)).await else {
            bail!("the reply is still being sent");
        };
        let now = now_ms();
        let known = book.get(id);
        if known.as_ref().is_some_and(|t| t.sent.is_some()) {
            tracing::info!(session = %self.session, "a reply sent again was delivered before");
            return Ok(None);
        }
        // From when it may show, and when it was first sent.
        let tried = match (known, tried_ago) {
            (Some(t), _) => Some((t.at, t.at)),
            (None, Some(ago)) => {
                let first = now.saturating_sub(ago);
                Some((first.saturating_sub(SKEW_MS), first))
            }
            (None, None) => None,
        };
        if let Some((since, first)) = tried {
            loop {
                let others = book.others(id, self.session);
                let arrived = self.cli.arrived(self.session, self.text, since, others);
                if let Some(at) = arrived.await? {
                    tracing::info!(session = %self.session, "a reply sent again had arrived");
                    self.keep(book.sent(id, self.session, at));
                    return Ok(None);
                }
                if now_ms() >= first + SETTLE_MS {
                    break;
                }
                tokio::time::sleep(LOOK).await;
            }
        }
        book.trying(id, self.session, tried.map_or(now, |(since, _)| since))?;
        let e = match self.deliver_by(until, tried.is_some()).await {
            Ok(()) => {
                self.keep(book.sent(id, self.session, now_ms()));
                return Ok(None);
            }
            Err(e) => e,
        };
        let said = format!("{e:#}");
        if said.contains(REPLY_QUEUED) {
            // Its machine has it, and gives it to the session when that next starts.
            self.keep(book.sent(id, self.session, now_ms()));
            return Ok(Some(said));
        }
        if !said.contains(REPLY_UNSURE) {
            self.keep(book.forget(id, now_ms()));
        }
        Err(e)
    }

    /// Without it the reply still counts as tried, and is looked for when it is sent again.
    fn keep(&self, kept: anyhow::Result<()>) {
        if let Err(e) = kept {
            tracing::warn!(session = %self.session, "{e:#}");
        }
    }
}

/// Whether `text` starts with a slash command, which Claude Code runs rather than answers with. A
/// path is none.
fn slash_command(text: &str) -> bool {
    let word = text.split_whitespace().next().unwrap_or_default();
    word.strip_prefix('/').is_some_and(|name| {
        let part = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_' | ':' | '.');
        !name.is_empty() && name.chars().all(part)
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_reply_is_tried_then_sent_and_outlives_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let r = Replies::new(d.path());
        assert_eq!(r.get("a"), None);
        r.trying("a", "s1", 1_000).unwrap();
        // The first try counts.
        r.trying("a", "s1", 2_000).unwrap();
        let t = Replies::new(d.path()).get("a").unwrap();
        assert_eq!((t.at, t.sent), (1_000, None));
        r.sent("a", "s1", 3_000).unwrap();
        r.sent("b", "s1", 4_000).unwrap();
        r.sent("c", "s2", 5_000).unwrap();
        let t = Replies::new(d.path()).get("a").unwrap();
        assert_eq!((t.at, t.sent), (1_000, Some(3_000)));
        assert_eq!(r.others("b", "s1"), [3_000]);
        r.forget("a", 6_000).unwrap();
        assert_eq!(r.get("a"), None);
    }

    #[test]
    fn old_ones_go_and_a_broken_file_starts_anew() {
        let d = tempfile::tempdir().unwrap();
        let r = Replies::new(d.path());
        r.sent("old", "s1", 1_000).unwrap();
        r.sent("new", "s1", KEEP_MS + 2_000).unwrap();
        assert_eq!((r.get("old"), r.get("new").is_some()), (None, true));
        let many: BTreeMap<String, Tried> = (0..MAX_KEPT as u64 + 5)
            .map(|i| {
                let t = Tried {
                    session: "s1".into(),
                    at: KEEP_MS + i,
                    sent: None,
                };
                (format!("m{i}"), t)
            })
            .collect();
        let file = d.path().join(FILE);
        std::fs::write(&file, serde_json::to_vec(&many).unwrap()).unwrap();
        r.trying("last", "s1", KEEP_MS + 1_000_000).unwrap();
        assert_eq!(r.read().len(), MAX_KEPT);
        assert!(r.get("m0").is_none() && r.get("last").is_some());
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(r.get("last"), None);
        r.trying("x", "s1", 5).unwrap();
        assert!(r.get("x").is_some());
    }

    #[tokio::test]
    async fn one_id_has_its_turn_at_a_time() {
        let d = tempfile::tempdir().unwrap();
        let r = Replies::new(d.path());
        let first = r.turn("a").await;
        let _other = r.turn("b").await;
        let wait = std::time::Duration::from_millis(50);
        assert!(tokio::time::timeout(wait, r.turn("a")).await.is_err());
        drop(first);
        assert!(tokio::time::timeout(wait * 100, r.turn("a")).await.is_ok());
    }

    use super::super::dialogs::tests::{heard, until, Rig, SID};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A session with a transcript and a background service that answers each request with
    /// `says`, or not at all.
    struct Session {
        rig: Rig,
        cli: ClaudeCli,
        seen: Arc<Mutex<Vec<Value>>>,
        says: Arc<Mutex<&'static str>>,
        fleet: tempfile::TempDir,
    }

    const OK: &str = "{\"ok\":true}\n";

    impl Session {
        async fn new() -> Session {
            let rig = Rig::new(true).await;
            let fleet = tempfile::tempdir().unwrap();
            let sock = fleet.path().join("c.sock");
            let listener = tokio::net::UnixListener::bind(&sock).unwrap();
            let seen: Arc<Mutex<Vec<Value>>> = Arc::default();
            let says = Arc::new(Mutex::new(OK));
            let (log, answer) = (seen.clone(), says.clone());
            tokio::spawn(async move {
                while let Ok((stream, _)) = listener.accept().await {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    let _ = BufReader::new(read).read_line(&mut line).await;
                    log.lock()
                        .unwrap()
                        .push(serde_json::from_str(&line).unwrap());
                    let says = *answer.lock().unwrap();
                    let _ = write.write_all(says.as_bytes()).await;
                }
            });
            let mut cli = rig.profiles.all()[1].cli.clone();
            cli.set_control_socket(sock);
            Session {
                rig,
                cli,
                seen,
                says,
                fleet,
            }
        }

        fn out<'a>(&'a self, text: &'a str, dialog: Option<&'a str>) -> Outgoing<'a> {
            Outgoing {
                cli: &self.cli,
                dialogs: self.rig.profiles.dialogs(),
                session: SID,
                text,
                images: &[],
                dialog,
                image_dir: self.fleet.path().join("img"),
            }
        }

        async fn deliver(&self, text: &str, dialog: Option<&str>) -> anyhow::Result<()> {
            self.out(text, dialog).deliver(REPLY_DEADLINE).await
        }

        async fn once(
            &self,
            id: &str,
            text: &str,
            ago: Option<u64>,
        ) -> anyhow::Result<Option<String>> {
            let out = self.out(text, None);
            out.deliver_once(self.fleet.path(), id, ago).await
        }

        /// The texts the background service was given.
        fn sent(&self) -> Vec<String> {
            let seen = self.seen.lock().unwrap();
            let text = |v: &Value| v["text"].as_str().unwrap_or_default().to_owned();
            seen.iter().map(text).collect()
        }

        fn known(&self, id: &str) -> Option<bool> {
            let t = Replies::new(self.fleet.path()).get(id)?;
            Some(t.sent.is_some())
        }

        /// The session shows that it has `text`.
        fn shows(&self, text: &str) {
            let fmt = &time::format_description::well_known::Rfc3339;
            let at = time::OffsetDateTime::now_utc().format(fmt).unwrap();
            self.rig
                .row(json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": at, "content": text}));
        }

        /// Opens a dialog `t1` of `questions`, with a hook beside it.
        async fn asks(&self, questions: Value) -> tokio::net::UnixStream {
            self.rig.asks("t1", questions.clone());
            let mut input = self.rig.input();
            input["tool_input"]["questions"] = questions;
            let c = self.rig.hook(&input).await;
            until(|| self.rig.marked().as_deref() == Some("t1")).await;
            c
        }
    }

    fn color() -> Value {
        json!({"question": "Which color?", "header": "Color", "multiSelect": false,
               "options": [{"label": "Red"}, {"label": "Blue"}]})
    }

    /// Whatever else is open in front of it, which the background service only queues it behind.
    #[tokio::test]
    async fn a_reply_answers_the_question_that_waits() {
        for (text, dialog) in [("Blue", None), ("Neither, make it green", Some("t1"))] {
            let s = Session::new().await;
            let c = s.asks(json!([color()])).await;
            let session = async {
                let got: Value = serde_json::from_str(&heard(c).await).unwrap();
                assert_eq!(got["answers"], json!({"Which color?": text}));
                s.rig.answered("t1", got["answers"].clone());
            };
            let (r, ()) = tokio::join!(s.deliver(text, dialog), session);
            r.unwrap();
            assert!(s.sent().is_empty(), "nothing beside it");
        }
    }

    /// The same words again, meant as a message: they are not taken for the answer before them.
    #[tokio::test]
    async fn the_words_of_an_answer_can_be_said_again() {
        let s = Session::new().await;
        let c = s.asks(json!([color()])).await;
        let session = async {
            heard(c).await;
            until(|| s.rig.marked().is_none()).await;
            // The session has not shown the first one yet, and then has.
            s.once("b", "Blue", None).await.unwrap();
            s.rig.answered("t1", json!({"Which color?": "Blue"}));
            s.once("c", "Blue", None).await.unwrap();
        };
        let (r, ()) = tokio::join!(s.once("a", "Blue", None), session);
        r.unwrap();
        assert_eq!(s.sent(), ["Blue", "Blue"]);
        // The first one, sent again: it was in the dialog.
        s.once("a", "Blue", Some(5)).await.unwrap();
        assert_eq!(s.sent().len(), 2);
    }

    #[tokio::test]
    async fn other_replies_go_through_the_background_service() {
        let s = Session::new().await;
        // No question open.
        s.deliver("Go on.", None).await.unwrap();
        let mut size = color();
        size["question"] = json!("Which size?");
        let c = s.asks(json!([color(), size])).await;
        // Several questions, and a command.
        s.deliver("Color: Red", None).await.unwrap();
        assert_eq!(s.sent(), ["Go on.", "Color: Red"]);
        drop(c);
        until(|| s.rig.marked().is_none()).await;

        let s = Session::new().await;
        let c = s.asks(json!([color()])).await;
        s.deliver("/compact keep the plan", None).await.unwrap();
        assert_eq!(s.sent(), ["/compact keep the plan"]);
        // Words that must not reach a dialog, or are for another one.
        for dialog in ["", "t0"] {
            let e = s.deliver("Blue", Some(dialog)).await.unwrap_err();
            assert_eq!(e.to_string(), crate::fleet::proto::MOVED_ON);
        }
        assert_eq!(s.rig.marked().as_deref(), Some("t1"), "it still waits");
        // The hook is gone.
        drop(c);
        until(|| s.rig.marked().is_none()).await;
        s.deliver("Blue", None).await.unwrap();
        assert_eq!(s.sent(), ["/compact keep the plan", "Blue"]);
    }

    #[test]
    fn a_path_is_no_slash_command() {
        for (text, is) in [
            ("/compact", true),
            (" /plugin:run now", true),
            ("/usr/bin is fine", false),
            ("/", false),
            ("Run /compact", false),
        ] {
            assert_eq!(slash_command(text), is, "{text}");
        }
    }

    #[tokio::test]
    async fn one_id_is_delivered_once() {
        let s = Session::new().await;
        for _ in 0..2 {
            assert_eq!(s.once("a", "Go on.", None).await.unwrap(), None);
        }
        s.once("a", "Go on.", Some(60_000)).await.unwrap();
        assert_eq!(s.sent(), ["Go on."]);
        // Two at once.
        let (x, y) = tokio::join!(s.once("b", "And?", None), s.once("b", "And?", Some(5)));
        assert!(x.is_ok() && y.is_ok());
        // The same words again, on purpose.
        s.once("c", "Go on.", None).await.unwrap();
        assert_eq!(s.sent(), ["Go on.", "And?", "Go on."]);
    }

    /// The background service took the request and never answered.
    #[tokio::test]
    async fn one_that_may_have_arrived_is_looked_for_first() {
        for arrives in [true, false] {
            let s = Session::new().await;
            *s.says.lock().unwrap() = "";
            let e = s.once("a", "Go on.", None).await.unwrap_err();
            assert!(e.to_string().contains(REPLY_UNSURE), "{e}");
            assert_eq!(s.known("a"), Some(false));
            *s.says.lock().unwrap() = OK;
            if arrives {
                s.shows("Go on.");
            }
            s.once("a", "Go on.", Some(100)).await.unwrap();
            let times = if arrives { 1 } else { 2 };
            assert_eq!(s.sent().len(), times, "arrives: {arrives}");
            assert_eq!(s.known("a"), Some(true));
        }
    }

    /// Sent before its session moved here, with its transcript.
    #[tokio::test]
    async fn one_tried_on_another_machine_is_looked_for_too() {
        let s = Session::new().await;
        s.shows("Go on.");
        s.once("a", "Go on.", Some(2_000)).await.unwrap();
        assert!(s.sent().is_empty());
        s.once("b", "Something else.", Some(2_000)).await.unwrap();
        // That row is of the reply before it.
        s.once("c", "Go on.", Some(2_000)).await.unwrap();
        assert_eq!(s.sent(), ["Something else.", "Go on."]);
    }

    #[tokio::test]
    async fn one_that_was_refused_is_as_if_never_sent() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = "{\"ok\":false,\"code\":\"EOTHER\",\"error\":\"no\"}\n";
        assert!(s.once("a", "Go on.", None).await.is_err());
        assert_eq!(s.known("a"), None);
        *s.says.lock().unwrap() = OK;
        s.once("a", "Go on.", None).await.unwrap();
        assert_eq!((s.sent().len(), s.known("a")), (2, Some(true)));
    }

    /// Its machine has it, and gives it to the session when that starts.
    #[tokio::test]
    async fn one_queued_for_a_session_that_did_not_start_is_delivered() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = "{\"ok\":false,\"code\":\"ENOJOB\",\"error\":\"no job\"}\n";
        s.rig.f.sessions(1, &[("job1", SID, "/w/shop")]);
        let bin = s.rig.f.root().join("bin/claude");
        let script = std::fs::read_to_string(&bin).unwrap();
        std::fs::write(&bin, script.replace("  *) true ;;", "  *) exit 1 ;;")).unwrap();
        // On a loaded machine the reply answers before the start has failed, with no note.
        let note = s.once("a", "Go on.", None).await.unwrap();
        assert!(note.is_none_or(|n| n.contains(REPLY_QUEUED)));
        assert_eq!(s.once("a", "Go on.", Some(5)).await.unwrap(), None);
        let job = s.rig.f.dir(1).join("jobs/job1/state.json");
        let job: Value = serde_json::from_slice(&std::fs::read(job).unwrap()).unwrap();
        assert_eq!(job["queuedPrompt"], "Go on.");
        // Without a record of it, there is still the job.
        std::fs::remove_file(s.fleet.path().join(FILE)).unwrap();
        let before = s.sent().len();
        s.once("a", "Go on.", Some(5)).await.unwrap();
        assert_eq!(s.sent().len(), before);
    }
}
