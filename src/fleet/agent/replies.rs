//! What became of the replies sent here ([`Command::Reply`](crate::fleet::proto::Command)), so that
//! one sent again under the same `send_id` is not delivered again: `replies.json` in the fleet
//! folder. It has ids, times and a fingerprint of the words, never the words.
//!
//! A reply is noted as tried before it goes and as sent once the session has it. One that was only
//! tried (the agent stopped meanwhile, the background service never answered) may have arrived:
//! the session's transcript tells ([`crate::fleet::claude::arrived`]). So it does for one that this
//! file knows nothing of and that was sent before, as its session was on another machine then.
//! Where the same words were sent more than once, the other notes say which row is whose.

use std::collections::{BTreeMap, HashMap};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, PoisonError, Weak};
use std::time::{Duration, Instant};

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use sha2::{Digest, Sha256};
use tokio::sync::OwnedMutexGuard;

use super::dialogs::Dialogs;
use crate::fleet::claude::actions::{REPLY_DEADLINE, REPLY_QUEUED};
use crate::fleet::claude::arrived::{even, letters, Other, Sought};
use crate::fleet::claude::reply::REPLY_UNSURE;
use crate::fleet::claude::ClaudeCli;
use crate::fleet::dialog::{self, DialogAnswer};
use crate::fleet::proto::{CommandResult, PastedImage, ANSWER_UNSURE, NO_HOOK};
use crate::fsutil::{atomic_write, FileLock};
use crate::util::{now_ms, random_hex};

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
    /// When the last try began, and when it ended without the session having it for sure. None:
    /// it runs, or its agent stopped.
    last: u64,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    ended: Option<u64>,
    /// When the session had it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub sent: Option<u64>,
    /// It went as a text, not only as answers to a dialog's questions.
    #[serde(default)]
    text: bool,
    /// The dialog that has it as its answer, by the hook beside it.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    dialog: Option<String>,
    /// The dialog it was for, whichever way it went.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    named: Option<String>,
    /// The session may have been given it: a try whose end nobody knows, here or, before the
    /// first one here, on another machine.
    #[serde(default)]
    given: bool,
    /// [`mark`]s of its words, and of their letters and digits alone.
    words: String,
    letters: String,
}

/// A fingerprint of `words` that only tells whether other words are the same: made with the
/// reply's own `id`, so two replies' can't be compared by themselves.
fn mark(id: &str, words: &str) -> String {
    hex::encode(&Sha256::digest(format!("{id}\n{words}").as_bytes())[..12])
}

impl Tried {
    fn new(id: &str, session: &str, text: &str, at: u64) -> Tried {
        Tried {
            session: session.to_owned(),
            at,
            last: at,
            ended: None,
            sent: None,
            text: false,
            dialog: None,
            named: None,
            given: false,
            words: mark(id, &even(text)),
            letters: mark(id, &letters(text)),
        }
    }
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

    /// The other replies its session has, beside the one with this `id` and `text`. Blocking.
    fn others(&self, id: &str, session: &str, text: &str) -> Vec<Other> {
        let (words, bare) = (even(text), letters(text));
        let all = self.read().into_iter();
        all.filter(|(i, t)| i != id && t.session == session)
            .filter_map(|(i, t)| {
                Some(Other {
                    at: t.at,
                    sent: t.sent?,
                    same_words: t.words == mark(&i, &words),
                    same_letters: t.letters == mark(&i, &bare),
                    dialog: t.dialog,
                    named: t.named,
                })
            })
            .collect()
    }

    /// Blocking.
    fn put(&self, id: &str, t: Tried) -> anyhow::Result<()> {
        let now = t.at.max(t.last);
        let kept = || -> anyhow::Result<()> {
            // Another agent process may run here for a moment, while one takes over.
            let _lock = FileLock::acquire(&self.dir.join("replies.lock"))?;
            let mut all = self.read();
            all.insert(id.to_owned(), t);
            all.retain(|_, t| now.saturating_sub(t.last) < KEEP_MS);
            if all.len() > MAX_KEPT {
                let mut ages: Vec<u64> = all.values().map(|t| t.last).collect();
                ages.sort_unstable();
                let oldest = ages[ages.len() - MAX_KEPT];
                all.retain(|_, t| t.last >= oldest);
            }
            atomic_write(&self.dir.join(FILE), &serde_json::to_vec(&all)?, 0o600)?;
            Ok(())
        };
        kept().with_context(|| format!("keep {FILE}"))
    }

    /// [`Self::put`], for a reply that is on its way already. Without the note it still counts as
    /// tried, and is looked for when it is sent again.
    fn note(&self, id: &str, t: Tried) {
        if let Err(e) = self.put(id, t) {
            tracing::warn!("{e:#}");
        }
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
}

/// How much earlier than a view says a reply may have been sent first: its request to do it again
/// can take that long to get here (a slow phone, a machine that was away), and two machines'
/// clocks differ.
const MARGIN_MS: u64 = 120_000;
/// How long after a try ended the reply may still show in its session: clearly longer than the
/// background service is waited for ([`crate::fleet::claude::reply`]), which may still have taken it.
const SETTLE_MS: u64 = if cfg!(test) { 300 } else { 15_000 };
/// How long the background service gets to show what it took before, once it answers again.
const CATCH_UP: Duration = Duration::from_millis(if cfg!(test) { 100 } else { 2_000 });
/// How long word is waited for of a reply to a plan that was approved, perhaps by that reply.
const DOUBT_MS: u64 = 10 * 60 * 1000;
/// The most that is waited for that here. Past it nobody can tell yet.
const SETTLE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 600 } else { 20_000 });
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
    /// Deliver it: to the hook that waits beside the session's open question, or else through
    /// Claude Code's background service. Answers the dialog that has it, for a hook.
    async fn to_session(&self, by: &str, until: Instant) -> anyhow::Result<Option<String>> {
        if let Some(dialog) = self.to_hook(by).await? {
            crate::fleet::claude::model::note_reply(self.session);
            return Ok(Some(dialog));
        }
        let text = super::images::attach(&self.image_dir, self.text, self.images)?;
        let left = until.saturating_duration_since(Instant::now());
        self.cli
            .reply_with(self.session, &text, self.dialog, left)
            .await?;
        Ok(None)
    }

    /// The dialog whose hook took it as the answer to the session's only question. The background
    /// service would answer that too, but not while something else is open in front of it (a
    /// subagent's permission prompt, say): then Claude Code queues the words behind the question,
    /// which goes on waiting for an answer.
    async fn to_hook(&self, by: &str) -> anyhow::Result<Option<String>> {
        if self.text.trim().is_empty() || slash_command(self.text) {
            return Ok(None);
        }
        let asked = self.dialogs.only_question(self.session, self.dialog, by);
        let Some((id, question)) = asked else {
            return Ok(None);
        };
        let Ok(transcript) = self.cli.transcript_file(self.session, None).await else {
            return Ok(None);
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
                (&self.image_dir, Some(by)),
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
        // Otherwise nothing of it was used: it goes as any other. So does one that only says the
        // same as an answer that was faster, unless it is for that very dialog.
        let its = self.dialog.is_some() || self.dialogs.was_given(&id, by);
        Ok((r.ok && its).then_some(id))
    }

    /// Deliver it, once for each `id` however often it is asked for. `tried_ago`: it was sent
    /// before, first that many ms ago. Answers what is worth a note, if anything.
    pub async fn deliver(
        &self,
        fleet_dir: &Path,
        id: Option<&str>,
        tried_ago: Option<u64>,
    ) -> anyhow::Result<Option<String>> {
        let until = Instant::now() + REPLY_DEADLINE;
        let book = Replies::new(fleet_dir);
        let Some(id) = id else {
            // Nobody asks for it again, but its row in the transcript is no other reply's.
            let id = format!(":reply-{}", random_hex(8));
            let mut tried = Tried::new(&id, self.session, self.text, now_ms());
            tried.named = self.is_for(&id);
            let dialog = self.to_session(&id, until).await?;
            book.note(
                &id,
                Tried {
                    sent: Some(now_ms()),
                    text: true,
                    dialog,
                    ..tried
                },
            );
            return Ok(None);
        };
        let Ok(_turn) = tokio::time::timeout(REPLY_DEADLINE, book.turn(id)).await else {
            bail!("the reply is still being sent; {REPLY_UNSURE}");
        };
        let known = book.get(id);
        if known.as_ref().is_some_and(|t| t.sent.is_some()) {
            tracing::info!(session = %self.session, "a reply sent again was delivered before");
            return Ok(None);
        }
        let here = known.is_some();
        let now = now_ms();
        let first = |at| Tried::new(id, self.session, self.text, at);
        // What is known of it, and until when the last try may still show; none for a first one.
        let (mut tried, settled) = match (known, tried_ago) {
            // The words are these: a dialog's answers may have been tried under its id before.
            (Some(t), _) => {
                // Its time is that of the first try, wherever that was.
                let end = t
                    .ended
                    .unwrap_or(t.last + REPLY_DEADLINE.as_millis() as u64);
                let words = first(t.at);
                let t = Tried {
                    words: words.words,
                    letters: words.letters,
                    ..t
                };
                (t, Some(end + SETTLE_MS))
            }
            // Never tried here: what another machine did with it came along with the transcript.
            (None, Some(ago)) => {
                let mut t = first(began(now, ago));
                t.given = true;
                (t, Some(now))
            }
            (None, None) => (first(now), None),
        };
        if let Some(settled) = settled {
            let look = Look {
                cli: self.cli,
                book: &book,
                id,
                session: self.session,
                text: self.text,
                dialog: self.dialog.or(tried.named.as_deref()),
            };
            let mut arrived = look.settled(&tried, settled).await;
            if tried.given && matches!(arrived, Ok(None)) {
                // One that is stuck takes another copy each time, and delivers all of them later.
                if !self.cli.service_answers(self.session).await {
                    bail!("Claude Code's background service does not answer; {REPLY_UNSURE}");
                }
                if here {
                    tokio::time::sleep(CATCH_UP).await;
                    arrived = look.settled(&tried, 0).await;
                }
            }
            // Whatever kept it from looking, nobody knows.
            if let Some(at) = arrived.context(REPLY_UNSURE)? {
                tracing::info!(session = %self.session, "a reply sent again had arrived");
                tried.sent = Some(at);
                tried.text = true;
                book.note(id, tried);
                return Ok(None);
            }
        }
        let before = (tried.ended, tried.given);
        (tried.last, tried.ended, tried.text) = (now_ms(), None, true);
        (tried.given, tried.named) = (true, self.is_for(id).or(tried.named));
        book.put(id, tried.clone())?;
        let done = self.to_session(id, until).await;
        let now = now_ms();
        let said = done.as_ref().err().map(|e| format!("{e:#}"));
        let said = said.unwrap_or_default();
        // Queued, its machine gives it to the session when that next starts.
        let queued = said.contains(REPLY_QUEUED);
        if done.is_ok() || queued {
            tried.sent = Some(now);
            tried.dialog = done.ok().flatten();
            book.note(id, tried);
            return Ok(queued.then_some(said));
        }
        (tried.ended, tried.given) = match said.contains(REPLY_UNSURE) {
            true => (Some(now), true),
            // Nothing of it was delivered, so there is nothing to wait for.
            false => (before.0.or(Some(now.saturating_sub(SETTLE_MS))), before.1),
        };
        book.note(id, tried);
        done.map(|_| None)
    }

    /// The dialog it is for: the one it names, or whose hook it goes to.
    fn is_for(&self, by: &str) -> Option<String> {
        if let Some(d) = self.dialog.filter(|d| !d.is_empty()) {
            return Some(d.to_owned());
        }
        let to_hook = !slash_command(self.text);
        let asked = to_hook.then(|| self.dialogs.only_question(self.session, self.dialog, by));
        asked.flatten().map(|(id, _)| id)
    }
}

/// When a reply was sent first, at the earliest: that many ms ago, says who sends it.
fn began(now: u64, ago: u64) -> u64 {
    now.saturating_sub(ago).saturating_sub(MARGIN_MS)
}

/// A reply that was tried before, as its session is asked for it.
struct Look<'a> {
    cli: &'a ClaudeCli,
    book: &'a Replies,
    id: &'a str,
    session: &'a str,
    text: &'a str,
    dialog: Option<&'a str>,
}

impl Look<'_> {
    /// When it got to the session, once nothing of it can come any more (`settled`). Fails while
    /// that can't be told.
    async fn settled(&self, tried: &Tried, settled: u64) -> anyhow::Result<Option<u64>> {
        let until = Instant::now() + SETTLE_WAIT;
        loop {
            // Asked before it looks, or what shows in between would be missed.
            let now = now_ms();
            let over = now >= settled;
            let sought = Sought {
                text: self.text,
                dialog: self.dialog,
                given: tried.given,
                doubt: now < tried.at + MARGIN_MS + DOUBT_MS,
                since: tried.at,
                others: self.book.others(self.id, self.session, self.text),
            };
            if let Some(at) = self.cli.arrived(self.session, sought).await? {
                return Ok(Some(at));
            }
            if over {
                return Ok(None);
            }
            if Instant::now() >= until {
                bail!("the reply may still be on its way");
            }
            tokio::time::sleep(LOOK).await;
        }
    }
}

/// Answers to a dialog's questions, for a session on this machine.
pub struct Answers<'a> {
    pub cli: &'a ClaudeCli,
    /// As the command's.
    pub text: Option<&'a str>,
    pub dialogs: &'a Dialogs,
    pub session: &'a str,
    pub transcript: &'a Path,
    pub dialog: &'a str,
    pub answers: &'a [DialogAnswer],
    pub images: &'a [PastedImage],
    pub image_dir: PathBuf,
}

impl Answers<'_> {
    /// Hand them to the hook that waits beside the dialog, once for each `id`.
    pub async fn deliver(
        &self,
        fleet_dir: &Path,
        id: Option<&str>,
        tried_ago: Option<u64>,
    ) -> CommandResult {
        let book = Replies::new(fleet_dir);
        // By the dialog: another answer to it can't get in.
        let own = format!(":answer-{}", self.dialog);
        let key = id.unwrap_or(&own);
        let Ok(_turn) = tokio::time::timeout(REPLY_DEADLINE, book.turn(key)).await else {
            return CommandResult::err(ANSWER_UNSURE);
        };
        let known = id.and_then(|id| book.get(id));
        match &known {
            Some(t) if t.sent.is_some() => {
                return CommandResult {
                    ok: true,
                    ..CommandResult::default()
                }
            }
            // Its text went, or may have: that is what is looked for.
            Some(t) if t.text => return CommandResult::err(NO_HOOK),
            _ => {}
        }
        let now = now_ms();
        let mut tried = match (known, tried_ago) {
            (Some(t), _) => t,
            (None, None) => Tried::new(key, self.session, "", now),
            // Never tried here: another machine may have sent them, also as their text.
            (None, Some(ago)) => {
                let mut t = Tried::new(key, self.session, "", began(now, ago));
                t.given = true;
                if let Some(text) = self.text {
                    let look = Look {
                        cli: self.cli,
                        book: &book,
                        id: key,
                        session: self.session,
                        text,
                        dialog: Some(self.dialog),
                    };
                    match look.settled(&t, 0).await {
                        Ok(None) => {}
                        Ok(Some(at)) => {
                            (t.sent, t.text) = (Some(at), true);
                            (t.words, t.letters) =
                                (mark(key, &even(text)), mark(key, &letters(text)));
                            t.named = Some(self.dialog.to_owned());
                            book.note(key, t);
                            return CommandResult {
                                ok: true,
                                ..CommandResult::default()
                            };
                        }
                        Err(e) => {
                            tracing::warn!("{e:#}");
                            return CommandResult::err(ANSWER_UNSURE);
                        }
                    }
                }
                t
            }
        };
        let before = tried.given;
        (tried.last, tried.ended, tried.given) = (now, None, true);
        tried.named = Some(self.dialog.to_owned());
        if id.is_some() {
            if let Err(e) = book.put(key, tried.clone()) {
                return CommandResult::err(format!("{e:#}"));
            }
        }
        let r = self
            .dialogs
            .answer(
                self.session,
                self.transcript,
                self.dialog,
                self.answers,
                self.images,
                (&self.image_dir, Some(key)),
            )
            .await;
        let now = now_ms();
        let unsure = r.error.as_deref() == Some(ANSWER_UNSURE);
        if r.ok {
            (tried.sent, tried.dialog) = (Some(now), Some(self.dialog.to_owned()));
        } else {
            (tried.ended, tried.given) = match unsure {
                true => (Some(now), true),
                false => (Some(now.saturating_sub(SETTLE_MS)), before),
            };
        }
        if r.ok || id.is_some() {
            book.note(key, tried);
        }
        r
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
    fn a_reply_is_noted_without_its_words_and_outlives_the_agent() {
        let d = tempfile::tempdir().unwrap();
        let r = Replies::new(d.path());
        assert_eq!(r.get("a"), None);
        let tried = Tried::new("a", "s1", "Paint it blue", 1_000);
        r.put("a", tried.clone()).unwrap();
        let known = Replies::new(d.path()).get("a").unwrap();
        assert_eq!((known.at, known.sent), (1_000, None));
        assert!(r.others("b", "s1", "Paint it blue").is_empty(), "not sent");
        let sent = Some(3_000);
        r.put("a", Tried { sent, ..tried }).unwrap();
        for (text, same) in [
            ("Paint  it blue", (true, true)),
            ("Paint it: blue!", (false, true)),
            ("Paint it red", (false, false)),
        ] {
            let o = r.others("b", "s1", text).remove(0);
            assert_eq!((o.same_words, o.same_letters), same, "{text}");
        }
        assert!(r.others("a", "s1", "Paint it blue").is_empty(), "itself");
        assert!(r.others("b", "s2", "Paint it blue").is_empty());
        let file = std::fs::read_to_string(d.path().join(FILE)).unwrap();
        assert!(!file.to_lowercase().contains("blue"), "{file}");
    }

    #[test]
    fn old_ones_go_and_a_broken_file_starts_anew() {
        let d = tempfile::tempdir().unwrap();
        let r = Replies::new(d.path());
        let put = |id: &str, at| r.put(id, Tried::new(id, "s1", "x", at)).unwrap();
        put("old", 1_000);
        put("new", KEEP_MS + 2_000);
        assert_eq!((r.get("old"), r.get("new").is_some()), (None, true));
        let many: BTreeMap<String, Tried> = (0..MAX_KEPT as u64 + 5)
            .map(|i| {
                let id = format!("m{i}");
                let t = Tried::new(&id, "s1", "x", KEEP_MS + i);
                (id, t)
            })
            .collect();
        let file = d.path().join(FILE);
        std::fs::write(&file, serde_json::to_vec(&many).unwrap()).unwrap();
        put("last", KEEP_MS + 1_000_000);
        assert_eq!(r.read().len(), MAX_KEPT);
        assert!(r.get("m0").is_none() && r.get("last").is_some());
        std::fs::write(&file, "{ not json").unwrap();
        assert_eq!(r.get("last"), None);
        put("x", 5);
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

    /// It takes the request and never says anything.
    const HANGS: &str = "hangs";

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
                let mut hung = Vec::new();
                while let Ok((stream, _)) = listener.accept().await {
                    let (read, mut write) = stream.into_split();
                    let mut line = String::new();
                    let _ = BufReader::new(read).read_line(&mut line).await;
                    log.lock()
                        .unwrap()
                        .push(serde_json::from_str(&line).unwrap());
                    let says = *answer.lock().unwrap();
                    if says == HANGS {
                        hung.push(write);
                        continue;
                    }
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
            let out = self.out(text, dialog);
            out.deliver(self.fleet.path(), None, None).await.map(drop)
        }

        async fn once(
            &self,
            id: &str,
            text: &str,
            ago: Option<u64>,
        ) -> anyhow::Result<Option<String>> {
            let out = self.out(text, None);
            out.deliver(self.fleet.path(), Some(id), ago).await
        }

        /// Answers the dialog `t1` by question.
        async fn answers(&self, id: Option<&str>, picked: &[(&str, &str)]) -> CommandResult {
            self.answers_again(id, picked, None).await
        }

        /// The same, tried before: that long ago, and what they say as one text.
        async fn answers_again(
            &self,
            id: Option<&str>,
            picked: &[(&str, &str)],
            before: Option<(u64, &str)>,
        ) -> CommandResult {
            let answers: Vec<DialogAnswer> = (picked.iter())
                .map(|(q, label)| DialogAnswer {
                    question: (*q).into(),
                    picked: vec![(*label).into()],
                    ..DialogAnswer::default()
                })
                .collect();
            let all = Answers {
                cli: &self.cli,
                text: before.map(|(_, text)| text),
                dialogs: self.rig.profiles.dialogs(),
                session: SID,
                transcript: &self.rig.transcript,
                dialog: "t1",
                answers: &answers,
                images: &[],
                image_dir: self.fleet.path().join("img"),
            };
            all.deliver(self.fleet.path(), id, before.map(|(ago, _)| ago))
                .await
        }

        /// The texts the background service was given.
        fn sent(&self) -> Vec<String> {
            let seen = self.seen.lock().unwrap();
            let text = |v: &Value| v["text"].as_str().unwrap_or_default().to_owned();
            let replies = seen.iter().filter(|v| v["op"] == "reply");
            replies.map(text).collect()
        }

        /// The dialog or plan `id` ended with `result`, in that many ms.
        fn ended(&self, id: &str, result: &str, late: u64) {
            let at = time::OffsetDateTime::now_utc() + Duration::from_millis(late);
            let at = at.format(&time::format_description::well_known::Rfc3339);
            self.rig.row(
                json!({"type": "user", "timestamp": at.unwrap(), "message": {"content": [
                {"type": "tool_result", "tool_use_id": id, "content": result}]}}),
            );
        }

        fn plan(&self, id: &str) {
            self.rig.row(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "ExitPlanMode", "input": {"plan": "1."}}]}}));
        }

        fn known(&self, id: &str) -> Option<bool> {
            let t = Replies::new(self.fleet.path()).get(id)?;
            Some(t.sent.is_some())
        }

        /// The session shows that it has `text`.
        fn shows(&self, text: &str) {
            self.showed(text, Duration::ZERO);
        }

        /// The same, that long ago.
        fn showed(&self, text: &str, ago: Duration) {
            let fmt = &time::format_description::well_known::Rfc3339;
            let at = (time::OffsetDateTime::now_utc() - ago).format(fmt).unwrap();
            self.rig
                .row(json!({"type": "queue-operation", "operation": "enqueue",
                "timestamp": at, "content": text}));
        }

        /// The dialog `t1` has these answers, as the session shows it.
        fn answered(&self, answers: Value) {
            self.rig.row(
                json!({"type": "user", "timestamp": now(), "message": {"content": [
                {"type": "tool_result", "tool_use_id": "t1", "content": "Answered."}]},
                "toolUseResult": {"answers": answers}}),
            );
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

    fn now() -> String {
        let fmt = &time::format_description::well_known::Rfc3339;
        time::OffsetDateTime::now_utc().format(fmt).unwrap()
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
                s.answered(got["answers"].clone());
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
            s.answered(json!({"Which color?": "Blue"}));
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
            assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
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
        assert_eq!(s.known("a"), Some(false));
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

    /// Claude Code took longer over it than is waited for: the reply shows once it was given up.
    #[tokio::test]
    async fn one_that_shows_after_its_try_ended_is_waited_for() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = HANGS;
        let e = s.once("a", "Go on.", None).await.unwrap_err();
        assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        *s.says.lock().unwrap() = OK;
        let late = async {
            tokio::time::sleep(Duration::from_millis(SETTLE_MS / 3)).await;
            s.shows("Go on.");
        };
        let (r, ()) = tokio::join!(s.once("a", "Go on.", Some(5_000)), late);
        r.unwrap();
        assert_eq!(s.sent(), ["Go on."]);
    }

    /// Its agent stopped, or another one sends it right now: that try may go on for a while.
    #[tokio::test]
    async fn one_whose_try_never_ended_is_not_sent_meanwhile() {
        let s = Session::new().await;
        let book = Replies::new(s.fleet.path());
        let tried = Tried::new("a", SID, "Go on.", now_ms());
        book.put("a", tried.clone()).unwrap();
        let e = s.once("a", "Go on.", Some(5)).await.unwrap_err();
        assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        assert!(s.sent().is_empty());
        let last = now_ms() - REPLY_DEADLINE.as_millis() as u64 - SETTLE_MS;
        book.put("a", Tried { last, ..tried }).unwrap();
        s.once("a", "Go on.", Some(5)).await.unwrap();
        assert_eq!(s.sent(), ["Go on."]);
    }

    /// Two replies back to back: the row of the second is its own, however close to the first.
    #[tokio::test]
    async fn other_words_right_before_it_do_not_hide_a_reply() {
        let s = Session::new().await;
        s.once("a", "First.", None).await.unwrap();
        s.shows("First.");
        *s.says.lock().unwrap() = "";
        s.once("b", "Second.", None).await.unwrap_err();
        s.shows("Second.");
        *s.says.lock().unwrap() = OK;
        s.once("b", "Second.", Some(50)).await.unwrap();
        assert_eq!(s.sent(), ["First.", "Second."]);
    }

    /// A reply with the words of an answer the session just had, whose own first try is unsure or
    /// never got here: it is another message.
    #[tokio::test]
    async fn an_answer_with_the_same_words_is_not_the_reply() {
        for by_question in [false, true] {
            let s = Session::new().await;
            let c = s.asks(json!([color()])).await;
            let session = async {
                heard(c).await;
                s.answered(json!({"Which color?": "Blue"}));
            };
            let answer = async {
                match by_question {
                    true => assert!(s.answers(None, &[("Which color?", "Blue")]).await.ok),
                    false => drop(s.once("a", "Blue", None).await.unwrap()),
                }
            };
            tokio::join!(answer, session);
            s.once("never got here", "Blue", Some(3_000)).await.unwrap();
            assert_eq!(s.sent(), ["Blue"], "{by_question}");
            *s.says.lock().unwrap() = "";
            s.once("unsure", "Blue", None).await.unwrap_err();
            *s.says.lock().unwrap() = OK;
            s.once("unsure", "Blue", Some(50)).await.unwrap();
            assert_eq!(s.sent().len(), 3, "{by_question}");
        }
    }

    /// The hook has it, and the session is slow to show it: neither lost nor sent beside it.
    #[tokio::test]
    async fn an_answer_that_was_not_confirmed_is_asked_for_again() {
        let s = Session::new().await;
        let c = s.asks(json!([color()])).await;
        let (first, _) = tokio::join!(s.once("a", "Blue", None), heard(c));
        assert!(format!("{:#}", first.unwrap_err()).contains(REPLY_UNSURE));
        let late = async {
            tokio::time::sleep(Duration::from_millis(SETTLE_MS * 2)).await;
            s.answered(json!({"Which color?": "Blue"}));
        };
        let (again, ()) = tokio::join!(s.once("a", "Blue", Some(11_000)), late);
        again.unwrap();
        assert!(s.sent().is_empty());
    }

    /// Answers that went as one text, where no hook waited.
    #[tokio::test]
    async fn answers_that_went_as_text_are_not_too_late_the_next_time() {
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        let picked = [("Which color?", "Red")];
        let r = s.answers(Some("a"), &picked).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        s.once("a", "Color: Red", None).await.unwrap();
        s.answered(json!({"Which color?": "Color: Red"}));
        assert!(s.answers(Some("a"), &picked).await.ok);
        assert_eq!(s.sent(), ["Color: Red"]);
        // One whose text nobody knows the end of: the text is asked for, not the dialog.
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.answers(Some("b"), &picked).await;
        *s.says.lock().unwrap() = "";
        s.once("b", "Color: Red", None).await.unwrap_err();
        s.answered(json!({"Which color?": "Color: Red"}));
        let r = s.answers(Some("b"), &picked).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        s.once("b", "Color: Red", Some(50)).await.unwrap();
        assert_eq!(s.sent(), ["Color: Red"]);
    }

    /// The request to send it again took its time to get here.
    #[tokio::test]
    async fn one_that_came_long_before_the_view_says_is_found() {
        let s = Session::new().await;
        s.showed("Go on.", Duration::from_secs(60));
        s.once("a", "Go on.", Some(2_000)).await.unwrap();
        assert!(s.sent().is_empty());
        // Not one of this machine's own, with the same words.
        s.once("b", "Go on.", Some(2_000)).await.unwrap();
        assert_eq!(s.sent(), ["Go on."]);
    }

    #[tokio::test]
    async fn a_reply_to_a_plan_goes_while_that_plan_is_open() {
        let s = Session::new().await;
        let plan = |id: &str| {
            s.rig
                .row(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "ExitPlanMode", "input": {"plan": "1."}}]}}));
        };
        plan("p1");
        s.deliver("Yes, go ahead.", Some("p1")).await.unwrap();
        s.rig.row(
            json!({"type": "user", "timestamp": now(), "message": {"content": [
            {"type": "tool_result", "tool_use_id": "p1", "content": "User has approved your plan."}]}}),
        );
        plan("p2");
        let e = s.deliver("No, wait.", Some("p1")).await.unwrap_err();
        assert_eq!(e.to_string(), crate::fleet::proto::MOVED_ON);
        s.deliver("No, wait.", Some("p2")).await.unwrap();
        assert_eq!(s.sent(), ["Yes, go ahead.", "No, wait."]);
    }

    /// Another view's answer to the dialog is on its way: a reply to that dialog is too late, and no
    /// message of its own.
    #[tokio::test]
    async fn a_reply_to_a_dialog_that_was_just_answered_is_refused() {
        let s = Session::new().await;
        let c = s.asks(json!([color()])).await;
        let session = async {
            heard(c).await;
            until(|| s.rig.marked().is_none()).await;
            let late = async {
                tokio::time::sleep(Duration::from_millis(100)).await;
                s.answered(json!({"Which color?": "Red"}));
            };
            let (e, ()) = tokio::join!(s.deliver("Blue", Some("t1")), late);
            assert_eq!(e.unwrap_err().to_string(), crate::fleet::proto::MOVED_ON);
        };
        let (r, ()) = tokio::join!(s.answers(None, &[("Which color?", "Red")]), session);
        assert!(r.ok, "{r:?}");
        assert!(s.sent().is_empty());
    }

    const APPROVED: &str = "User has approved your plan. You can now start coding.";
    const REFUSED: &str = "The user doesn't want to proceed. To tell you how to proceed, \
                           the user said:\n";

    /// The owner approved the plan in the session while the reply was on its way.
    #[tokio::test]
    async fn an_approved_plan_has_no_reply_that_does_not_name_it() {
        let s = Session::new().await;
        s.plan("p1");
        *s.says.lock().unwrap() = "";
        s.once("a", "Go through the tests too", None)
            .await
            .unwrap_err();
        *s.says.lock().unwrap() = OK;
        s.ended("p1", APPROVED, 0);
        let again = s.once("a", "Go through the tests too", Some(50)).await;
        again.unwrap();
        assert_eq!(s.sent().len(), 2, "it was only tried");
    }

    /// The first try is of a reply to that plan, by the background service.
    #[tokio::test]
    async fn a_plans_result_is_the_reply_that_named_it() {
        let s = Session::new().await;
        s.plan("p1");
        let first = s.out("No, wait.", Some("p1"));
        first
            .deliver(s.fleet.path(), Some("a"), None)
            .await
            .unwrap();
        // It took Claude Code a while.
        s.ended("p1", &format!("{REFUSED}No, wait."), 5_000);
        s.once("b", "No, wait.", Some(3_000)).await.unwrap();
        assert_eq!(s.sent(), ["No, wait.", "No, wait."]);
    }

    /// Neither yes nor no, to a plan that was approved: it is over, unless the reply may have done it.
    #[tokio::test]
    async fn a_reply_to_an_approved_plan_is_not_unsure_for_ever() {
        let s = Session::new().await;
        s.plan("p1");
        let text = "Smaller steps would do.";
        let out = s.out(text, Some("p1"));
        let send = |ago| out.deliver(s.fleet.path(), Some("a"), ago);
        // Refused, so never handed over.
        *s.says.lock().unwrap() = "{\"ok\":false,\"code\":\"EOTHER\",\"error\":\"no\"}\n";
        send(None).await.unwrap_err();
        *s.says.lock().unwrap() = OK;
        s.ended("p1", APPROVED, 0);
        let e = send(Some(50)).await.unwrap_err();
        assert_eq!(format!("{e:#}"), crate::fleet::proto::MOVED_ON);
        // One that nobody here knows of: first that isn't known, and after a while it is over.
        let other = |id, ago| out.deliver(s.fleet.path(), Some(id), Some(ago));
        let e = other("b", 5_000).await.unwrap_err();
        assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        let e = other("c", 60 * 60_000).await.unwrap_err();
        assert_eq!(format!("{e:#}"), crate::fleet::proto::MOVED_ON);
        assert_eq!(s.sent().len(), 1);
    }

    /// The first try was made where the session was before: as a text that waits behind its dialog.
    #[tokio::test]
    async fn answers_tried_on_another_machine_are_looked_for_from_then_on() {
        let mut size = color();
        size["question"] = json!("Which size?");
        let picked = [("Which color?", "Red"), ("Which size?", "Blue")];
        let text = "Color: Red\nSize: Blue";
        for over in [true, false] {
            let s = Session::new().await;
            let questions = json!([color(), size]);
            let mut waits = None;
            match over {
                true => s.rig.asks("t1", questions),
                false => waits = Some(s.asks(questions).await),
            }
            s.showed(text, Duration::from_secs(80));
            if over {
                s.answered(json!({"Which color?": "Blue", "Which size?": "Blue"}));
            }
            // As the server does: the answers, then the text where they are too late.
            let before = Some((90_000, text));
            let r = s.answers_again(Some("a"), &picked, before).await;
            if !r.ok {
                let out = s.out(text, Some("t1"));
                let r = out.deliver(s.fleet.path(), Some("a"), Some(90_000)).await;
                r.unwrap();
            }
            assert!(s.sent().is_empty(), "over: {over}");
            if waits.is_some() {
                assert_eq!(s.rig.marked().as_deref(), Some("t1"), "nothing given to it");
            }
        }
    }

    /// The same, from a machine that says only when: its note of the answers hides nothing.
    #[tokio::test]
    async fn a_note_of_answers_tried_again_goes_back_as_far_as_their_text() {
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.showed("Color: Red", Duration::from_secs(80));
        let id = Some("a");
        let r = s.answers_again(id, &[("Which color?", "Red")], None).await;
        assert_eq!(
            r.error.as_deref(),
            Some(NO_HOOK),
            "a first try looks for none"
        );
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        let before = Some((90_000, "Never said."));
        let r = s
            .answers_again(id, &[("Which color?", "Red")], before)
            .await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        s.showed("Color: Red", Duration::from_secs(80));
        s.once("a", "Color: Red", Some(90_000)).await.unwrap();
        assert!(s.sent().is_empty());
    }

    /// Each copy that a stuck service takes would reach the session once it goes on.
    #[tokio::test]
    async fn a_service_that_never_answers_gets_one_copy() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = HANGS;
        for ago in [None, Some(5_000), Some(10_000)] {
            let e = s.once("a", "Go on.", ago).await.unwrap_err();
            assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        }
        assert_eq!(s.sent(), ["Go on."]);
        // It goes on: first with what it took, which shows a moment later.
        *s.says.lock().unwrap() = OK;
        let asked = s.seen.lock().unwrap().len();
        let late = async {
            until(|| s.seen.lock().unwrap().len() > asked).await;
            tokio::time::sleep(Duration::from_millis(20)).await;
            s.shows("Go on.");
        };
        let (r, ()) = tokio::join!(s.once("a", "Go on.", Some(20_000)), late);
        r.unwrap();
        assert_eq!(s.sent(), ["Go on."]);
    }

    #[tokio::test]
    async fn an_image_that_nobody_takes_is_refused_as_such() {
        let s = Session::new().await;
        let images = [PastedImage {
            id: 1,
            ext: "sh".into(),
            data: String::new(),
        }];
        let out = Outgoing {
            images: &images,
            ..s.out("Like this?", None)
        };
        let e = out.deliver(s.fleet.path(), Some("a"), None).await;
        let e = format!("{:#}", e.unwrap_err());
        assert!(e.contains(crate::fleet::proto::IMAGE_REFUSED), "{e}");
        assert!(s.sent().is_empty());
    }
}
