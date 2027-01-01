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

use super::dialogs::{self, Dialogs};
use super::prompts::Prompts;
use crate::fleet::claude::actions::{REPLY_DEADLINE, REPLY_QUEUED};
use crate::fleet::claude::arrived::{even, letters, Other, Sought};
use crate::fleet::claude::peek;
use crate::fleet::claude::reply::{Service, Target, REPLY_UNSURE};
use crate::fleet::claude::unwritten;
use crate::fleet::claude::ClaudeCli;
use crate::fleet::dialog::{self, DialogAnswer, Said, Shown};
use crate::fleet::plan;
use crate::fleet::proto::{
    CommandResult, PastedImage, ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, MOVED_ON, NOT_AS_SHOWN,
    NO_HOOK,
};
use crate::fleet::proto::{AT_PROMPT, ONLY_THERE};
use crate::fsutil::{atomic_write, FileLock};
use crate::util::{now_ms, random_hex};

mod after;

pub use after::Following;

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
    /// The `send_id` of an answer to a message, which is noted by that message ([`Following`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    by: Option<String>,
    /// The session may have been given it: a try whose end nobody knows, here or, before the
    /// first one here, on another machine.
    #[serde(default)]
    given: bool,
    /// The background service here may have a copy that it never answered for.
    #[serde(default)]
    copy: bool,
    /// It was tried on another machine first: `at` is what its sender says.
    #[serde(default)]
    elsewhere: bool,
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
            by: None,
            given: false,
            copy: false,
            elsewhere: false,
            words: mark(id, &even(text)),
            letters: mark(id, &letters(text)),
        }
    }

    /// One that was sent before, first that many ms ago, and that this machine knows nothing of.
    fn elsewhere(id: &str, session: &str, text: &str, ago: u64) -> Tried {
        Tried {
            given: true,
            elsewhere: true,
            ..Tried::new(id, session, text, now_ms().saturating_sub(ago))
        }
    }

    /// From when on it can be in its session.
    fn since(&self) -> u64 {
        let margin = if self.elsewhere { MARGIN_MS } else { 0 };
        self.at.saturating_sub(margin)
    }

    /// When the last try ended, at the latest.
    fn end(&self) -> u64 {
        let at_most = self.last + REPLY_DEADLINE.as_millis() as u64;
        self.ended.unwrap_or(at_most)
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
                    at: t.since(),
                    sent: t.sent?,
                    same_words: t.words == mark(&i, &words),
                    same_letters: t.letters == mark(&i, &bare),
                    dialog: t.dialog,
                    named: t.named,
                })
            })
            .collect()
    }

    /// When the last reply that `session` may have been given for a dialog that `is` it ended, as far as
    /// that is known, whatever its id: its own sender may not know that it was the same. Blocking.
    fn may_have(&self, session: &str, is: impl Fn(&str) -> bool) -> Option<u64> {
        let all = self.read().into_values();
        all.filter(|t| t.given && t.session == session && t.named.as_deref().is_some_and(&is))
            .map(|t| t.ended.unwrap_or(t.last))
            .max()
    }

    /// Blocking.
    fn put(&self, id: &str, t: Tried) -> anyhow::Result<()> {
        self.put_if(id, t, |_| true).map(drop)
    }

    /// Notes `t`, unless what is noted by now isn't as it `may` be. Whether it did. Blocking.
    fn put_if(
        &self,
        id: &str,
        t: Tried,
        may: impl FnOnce(Option<&Tried>) -> bool,
    ) -> anyhow::Result<bool> {
        let now = t.at.max(t.last);
        let kept = || -> anyhow::Result<bool> {
            // Another agent process may run here for a moment, while one takes over.
            let _lock = FileLock::acquire(&self.dir.join("replies.lock"))?;
            let mut all = self.read();
            if !may(all.get(id)) {
                return Ok(false);
            }
            all.insert(id.to_owned(), t);
            all.retain(|_, t| now.saturating_sub(t.last) < KEEP_MS);
            if all.len() > MAX_KEPT {
                let mut ages: Vec<u64> = all.values().map(|t| t.last).collect();
                ages.sort_unstable();
                let oldest = ages[ages.len() - MAX_KEPT];
                all.retain(|_, t| t.last >= oldest);
            }
            atomic_write(&self.dir.join(FILE), &serde_json::to_vec(&all)?, 0o600)?;
            Ok(true)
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
/// How long after a try that the background service never answered the reply goes again whatever
/// the session does: what takes the replies may be stuck, and would deliver every copy later.
const HUNG_MS: u64 = crate::fleet::proto::GIVE_UP_MS;
/// How long word is waited for of a reply to a plan that was approved, perhaps by that reply.
const DOUBT_MS: u64 = 10 * 60 * 1000;
/// The most that is waited for that here. Past it nobody can tell yet.
const SETTLE_WAIT: Duration = Duration::from_millis(if cfg!(test) { 600 } else { 20_000 });
const LOOK: Duration = Duration::from_millis(if cfg!(test) { 20 } else { 500 });

/// A reply for a session on this machine.
pub struct Outgoing<'a> {
    pub cli: &'a ClaudeCli,
    pub dialogs: &'a Dialogs,
    pub prompts: &'a Prompts,
    pub session: &'a str,
    pub text: &'a str,
    pub images: &'a [PastedImage],
    /// As the command's.
    pub dialog: Option<&'a str>,
    /// Where its images are kept.
    pub image_dir: PathBuf,
}

impl Outgoing<'_> {
    /// Deliver it: to the hook that waits beside the plan it names or the session's open question, or else through
    /// Claude Code's background service. Answers the dialog that has it, for a hook.
    async fn to_session(&self, by: &str, until: Instant) -> anyhow::Result<Option<String>> {
        if let Some(plan) = self.to_plan().await? {
            crate::fleet::claude::model::note_reply(self.session);
            return Ok(Some(plan));
        }
        if let Some(dialog) = self.to_hook(by).await? {
            crate::fleet::claude::model::note_reply(self.session);
            return Ok(Some(dialog));
        }
        if let Some(id) = self.dialog.filter(|id| unwritten::is_stand_in(id)) {
            let transcript = self.cli.transcript_file(self.session, None).await?;
            let rows = dialogs::read(&transcript).await.unwrap_or_default();
            let unclear = dialogs::is_open(&transcript, &rows, rows.real(id)).await;
            let raw = dialogs::raw_of(&transcript, rows, id).await;
            if raw.is_none() && unclear.is_none() {
                bail!("{IN_FRONT}");
            }
            if raw.is_some_and(|q| q.as_array().is_some_and(|q| q.len() > 1)) {
                bail!("{ONLY_THERE}");
            }
        }
        // The owner has one of a subagent before them, which the session doesn't show while its hook
        // waits: it may come up there any moment. (A question that is named is not that.)
        let named = self.dialog.is_some_and(|d| !d.is_empty());
        if !named && !self.prompts.list(self.session).is_empty() {
            bail!("{AT_PROMPT}");
        }
        let (text, files) = super::images::attach_saved(&self.image_dir, self.text, self.images)?;
        let left = until.saturating_duration_since(Instant::now());
        let sent = self
            .cli
            .reply_with(self.session, &text, self.dialog.map(Into::into), left)
            .await;
        if let Err(e) = sent {
            // It is sent again and again while the prompt is open.
            if e.to_string() == AT_PROMPT {
                super::images::drop_saved(&files);
            }
            return Err(e);
        }
        Ok(None)
    }

    /// The plan that it names, once that has it: through the hook that waits beside it, or not at all.
    /// `None` when it names none, and for one whose process ended there: the words start the session
    /// again, as a message.
    async fn to_plan(&self) -> anyhow::Result<Option<String>> {
        let Some(id) = self.dialog.filter(|d| !d.is_empty()) else {
            return Ok(None);
        };
        let Ok(transcript) = self.cli.transcript_file(self.session, None).await else {
            return Ok(None);
        };
        if !super::plans::has(&transcript, id).await {
            return Ok(None);
        }
        let waits = self.dialogs.plans.waits(id);
        if !waits && self.cli.session_ended(self.session).await {
            return Ok(None);
        }
        // Meant for Claude Code, which is at the plan.
        if slash_command(self.text) {
            bail!("{AT_PROMPT}");
        }
        let (text, files) = super::images::attach_saved(&self.image_dir, self.text, self.images)?;
        let answer = plan::Answer::of(id, &text);
        let approves = answer.refused.is_none();
        let done = (self.dialogs.plans).answer(self.session, &transcript, answer);
        let done = done.await;
        let why = done.as_ref().err().map(|e| format!("{e:#}"));
        tracing::info!(
            session = %self.session,
            approves,
            outcome = why.as_deref().unwrap_or("ok"),
            "answer to a plan"
        );
        if why.is_some_and(|w| !w.contains(REPLY_UNSURE)) {
            super::images::drop_saved(&files);
        }
        done.map(|()| Some(id.to_owned()))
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
                &answers[..],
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
            bail!("{NOT_CONFIRMED}; {REPLY_UNSURE}");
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
        let now = now_ms();
        let first = |at| Tried::new(id, self.session, self.text, at);
        // What is known of it, and until when the last try may still show; none for a first one.
        let (mut tried, settled) = match (known, tried_ago) {
            // The words are these: a dialog's answers may have been tried under its id before.
            (Some(t), _) => {
                // Its time is that of the first try, wherever that was.
                let end = t.end();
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
                let t = Tried::elsewhere(id, self.session, self.text, ago);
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
                names: self.dialog.is_some(),
            };
            let mut arrived = look.settled(&tried, settled).await;
            if tried.given && matches!(arrived, Ok(None)) {
                let service = self.cli.service_state(self.session).await;
                if service == Service::Stuck {
                    bail!("Claude Code's background service does not answer; {REPLY_UNSURE}");
                }
                if tried.copy {
                    // Asked first: what shows by now may be the reply itself.
                    let past = past(self.cli, self.session, service, tried.end()).await;
                    tokio::time::sleep(CATCH_UP).await;
                    arrived = look.settled(&tried, 0).await;
                    if !past && matches!(arrived, Ok(None)) {
                        bail!("the last try had no answer, and may still arrive; {REPLY_UNSURE}");
                    }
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
        let before = tried.clone();
        (tried.last, tried.ended, tried.text) = (now_ms(), None, true);
        (tried.given, tried.copy) = (true, true);
        tried.named = self.is_for(id).or(tried.named);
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
        if said.contains(REPLY_UNSURE) {
            tried.ended = Some(now);
            // A hook had it, not the service.
            tried.copy = before.copy || !said.contains(NOT_CONFIRMED);
        } else {
            // Nothing of it was delivered, so there is nothing more to wait for than before.
            let long_ago = now.saturating_sub(SETTLE_MS);
            tried.ended = Some(if before.copy {
                before.end()
            } else {
                before.ended.unwrap_or(long_ago)
            });
            (tried.given, tried.copy) = (before.given, before.copy);
        }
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

/// Whether a try that ended then with no answer is no reason any more to hold the next one
/// back: another service runs by now, the session went on without it, or it is long ago.
async fn past(cli: &ClaudeCli, session: &str, service: Service, ended: u64) -> bool {
    let new = match service {
        Service::Up(since) => since > ended,
        Service::Stuck => false,
        Service::Gone => true,
    };
    new || now_ms() >= ended + HUNG_MS
        || (cli.wrote_last(session).await).is_some_and(|at| at > ended)
}

/// Why a text for a dialog that is not in the transcript didn't go, where that will pass.
const IN_FRONT: &str = "something else is open in the session; try again when that is done";
pub(super) const NOT_CONFIRMED: &str = "the session's dialog did not confirm it";

/// A reply that was tried before, as its session is asked for it.
struct Look<'a> {
    cli: &'a ClaudeCli,
    book: &'a Replies,
    id: &'a str,
    session: &'a str,
    text: &'a str,
    dialog: Option<&'a str>,
    /// Whether the reply names it itself.
    names: bool,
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
                names: self.names,
                given: tried.given,
                doubt: now < tried.at + DOUBT_MS,
                since: tried.since(),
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
    pub dialog: &'a str,
    pub answers: &'a [DialogAnswer],
    pub images: &'a [PastedImage],
    pub image_dir: PathBuf,
    /// As the command's.
    pub one_text: bool,
    /// As the command's.
    pub shown: Option<&'a [Shown]>,
}

/// How long after a try whose end nobody knows a dialog that is seen open may still take that one's
/// answer. For one that isn't seen it is [`DOUBT_MS`].
const MAY_STILL_TAKE_MS: u64 = 60_000;

/// How long the background service may take over the text of an answer: with what the hook and the
/// session are waited for, less than the server waits for all of it.
const TEXT_WAIT: Duration = Duration::from_secs(20);

impl Answers<'_> {
    /// Hand them to the hook that waits beside the dialog. Where none does, and the dialog has one
    /// question, they go into it as its one text, through Claude Code's background service: into
    /// this dialog, or nowhere. Once: a text that may be there or still come is asked for, and no
    /// other answer goes after it.
    async fn hook_or_text(&self, book: &Replies, key: &str) -> CommandResult {
        let Ok(transcript) = self.cli.transcript_file(self.session, None).await else {
            return CommandResult::err(NO_HOOK);
        };
        if let Some(before) = book.get(key).filter(|t| t.text) {
            return self.after(&before, &transcript).await;
        }
        let to_hook = || {
            let to = (self.image_dir.as_path(), Some(key));
            let (dialog, answers) = (self.dialog, self.answers);
            (self.dialogs).answer(self.session, &transcript, dialog, answers, self.images, to)
        };
        let mut tried = Tried::new(key, self.session, "", now_ms());
        tried.named = Some(self.dialog.to_owned());
        let mut r = to_hook().await;
        if r.error.as_deref() == Some(NO_HOOK) {
            let Some(text) = self.as_text(&transcript).await else {
                return r;
            };
            tried = Tried {
                text: true,
                given: true,
                named: tried.named,
                ..Tried::new(key, self.session, &text, now_ms())
            };
            if let Err(e) = book.put(key, tried.clone()) {
                tracing::warn!("{e:#}");
                return r;
            }
            let to = Target {
                id: self.dialog,
                or_nowhere: true,
            };
            let sent = self
                .cli
                .reply_with(self.session, &text, Some(to), TEXT_WAIT);
            r = match sent.await {
                Ok(()) => dialogs::took_text(&transcript, self.dialog, &text).await,
                Err(e) if format!("{e:#}").contains(REPLY_UNSURE) => {
                    CommandResult::err(ANSWER_UNSURE)
                }
                Err(e) => {
                    tracing::info!(session = %self.session, "no text to the dialog: {e:#}");
                    // Nothing of it went. The dialog may be over by now, or have its hook again.
                    (tried.text, tried.given) = (false, false);
                    book.note(key, tried.clone());
                    to_hook().await
                }
            };
        }
        if r.ok {
            (tried.sent, tried.dialog) = (Some(now_ms()), Some(self.dialog.to_owned()));
            book.note(key, tried);
        }
        r
    }

    /// The owner's answers to just what they were [`shown`](Answers::shown): to the hook that waits
    /// beside the dialog, or nowhere. Compared on every try; only this dialog's own note that they are
    /// in spares it.
    async fn as_shown(&self, book: &Replies, key: &str, tried_ago: Option<u64>) -> CommandResult {
        let now = now_ms();
        let known = book.get(key);
        if let Some(t) = &known {
            if t.session != self.session || t.named.as_deref() != Some(self.dialog) {
                return CommandResult::err(format!("{BAD_ANSWER}: its id is another reply's"));
            }
            if t.sent.is_some() {
                return CommandResult {
                    ok: true,
                    ..CommandResult::default()
                };
            }
        }
        let given = known.as_ref().is_some_and(|t| t.given);
        let transcript = self.cli.transcript_file(self.session, None).await.ok();
        let rows = match &transcript {
            Some(t) => dialogs::read(t).await,
            None => None,
        };
        let real = |id: &str| rows.as_ref().map_or(id, |r| r.real(id)).to_owned();
        let own = real(self.dialog);
        let doubt = book.may_have(self.session, |id| real(id) == own);
        let within = |t: Option<u64>, ms: u64| t.is_some_and(|t| now < t.saturating_add(ms));
        // Nobody can see whether the dialog has an answer.
        let unseen = || match doubt.or(tried_ago.map(|ago| now.saturating_sub(ago))) {
            None => CommandResult::err(NO_HOOK),
            t if within(t, DOUBT_MS) => CommandResult::err(ANSWER_UNSURE),
            Some(_) => CommandResult::err(MOVED_ON),
        };
        let Some(transcript) = transcript else {
            return unseen();
        };
        let may_have = doubt.is_some() || tried_ago.is_some();
        let ended = known.as_ref().and_then(|t| t.ended.or(Some(t.last)));
        let mut tried = known.unwrap_or_else(|| Tried::new(key, self.session, "", now));
        (tried.last, tried.ended, tried.given) = (now, None, true);
        tried.named = Some(self.dialog.to_owned());
        if let Err(e) = book.put(key, tried.clone()) {
            tracing::warn!("{e:#}");
            return CommandResult::err(match may_have {
                true => ANSWER_UNSURE.to_owned(),
                false => format!("{e:#}"),
            });
        }
        let said = Said {
            answers: self.answers,
            shown: self.shown,
        };
        let to = (self.image_dir.as_path(), Some(key));
        let answer = self
            .dialogs
            .answer(self.session, &transcript, self.dialog, said, &[], to);
        let mut r = answer.await;
        let unsure = r.error.as_deref() == Some(ANSWER_UNSURE);
        // Of this try, if its end isn't known: one that only can't tell about another doesn't put it off.
        let over = match unsure {
            true => Some(now_ms()),
            false => ended.filter(|_| given).or_else(|| Some(now_ms())),
        };
        match r.error.as_deref() {
            Some(NO_HOOK) if may_have => {
                // It surely isn't in only where the dialog is seen to wait still, for a while.
                let rows = dialogs::read(&transcript).await;
                let waits = match rows {
                    Some(rows) => {
                        dialogs::is_open(&transcript, &rows, rows.real(self.dialog)).await
                    }
                    None => None,
                };
                if waits != Some(true) {
                    r = unseen();
                } else if within(doubt, MAY_STILL_TAKE_MS) {
                    r = CommandResult::err(ANSWER_UNSURE);
                }
            }
            Some(e) if e.starts_with(NOT_AS_SHOWN) && within(doubt, MAY_STILL_TAKE_MS) => {
                r = CommandResult::err(ANSWER_UNSURE);
            }
            Some(e) if e.contains(MOVED_ON) && within(doubt, DOUBT_MS) => {
                r = CommandResult::err(ANSWER_UNSURE);
            }
            _ => {}
        }
        if r.ok {
            (tried.sent, tried.dialog) = (Some(now_ms()), Some(self.dialog.to_owned()));
        } else {
            tried.ended = over;
            tried.given = given || unsure;
        }
        book.note(key, tried);
        r
    }

    /// What there is to say when the dialog's text went already, or may have.
    async fn after(&self, before: &Tried, transcript: &Path) -> CommandResult {
        let rows = dialogs::read(transcript).await.unwrap_or_default();
        let Some(done) = (rows.done.iter()).find(|d| d.id == rows.real(self.dialog)) else {
            return CommandResult::err(ANSWER_UNSURE);
        };
        let shown = peek::questions(&serde_json::json!({"questions": done.raw}));
        let answers = Said::from(self.answers).of(&done.raw, &shown);
        match done.took(&dialog::as_text(&shown, &answers.unwrap_or_default())) {
            true => CommandResult {
                ok: true,
                ..CommandResult::default()
            },
            false if before.sent.is_some() => CommandResult::err(ANSWERED_FIRST),
            false => CommandResult::err(ANSWER_UNSURE),
        }
    }

    /// They as the one text of the dialog. `None` when it has several questions (the text would
    /// close it with the others unanswered) or is over, and for what a text can't say: an image, a
    /// label with a hidden part, or a slash command, which Claude Code would run.
    async fn as_text(&self, transcript: &Path) -> Option<String> {
        let rows = dialogs::read(transcript).await?;
        let raw = dialogs::raw_of(transcript, rows, self.dialog).await?;
        let shown = peek::questions(&serde_json::json!({"questions": raw}));
        let answers = Said::from(self.answers).of(&raw, &shown).ok()?;
        dialog::given(&raw, &shown, &answers).ok()?;
        let text = dialog::as_text(&shown, &answers);
        let whole = shown.len() == 1
            && raw.as_array().is_some_and(|q| q.len() == 1)
            && self.images.is_empty()
            && !dialog::picks_hidden(&answers);
        (whole && !slash_command(&text)).then_some(text)
    }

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
        if self.shown.is_some() {
            return match id {
                Some(id) => self.as_shown(&book, id, tried_ago).await,
                None => CommandResult::err(format!("{BAD_ANSWER}: it has no id")),
            };
        }
        if self.one_text && id.is_none() {
            return self.hook_or_text(&book, key).await;
        }
        let known = id.and_then(|id| book.get(id));
        let may_have = known.as_ref().is_some_and(|t| t.given);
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
                let mut t = Tried::elsewhere(key, self.session, "", ago);
                if let Some(text) = self.text {
                    let look = Look {
                        cli: self.cli,
                        book: &book,
                        id: key,
                        session: self.session,
                        text,
                        dialog: Some(self.dialog),
                        names: true,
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
        let Ok(transcript) = self.cli.transcript_file(self.session, None).await else {
            return CommandResult::err(NO_HOOK);
        };
        let before = tried.given;
        (tried.last, tried.ended, tried.given) = (now, None, true);
        tried.named = Some(self.dialog.to_owned());
        if id.is_some() {
            if let Err(e) = book.put(key, tried.clone()) {
                tracing::warn!("{e:#}");
                return CommandResult::err(match may_have {
                    // The dialog was not asked about the try before.
                    true => ANSWER_UNSURE.to_owned(),
                    false => format!("{e:#}"),
                });
            }
        }
        let r = self
            .dialogs
            .answer(
                self.session,
                &transcript,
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
pub(in crate::fleet) fn slash_command(text: &str) -> bool {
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

    use super::super::dialogs::tests::{heard, until, Rig};
    use serde_json::{json, Value};
    use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader};

    /// A session with a transcript and a background service that answers each request with
    /// `says`, or not at all.
    struct Session {
        rig: Rig,
        cli: ClaudeCli,
        seen: Seen,
        says: Arc<Mutex<&'static str>>,
        fleet: tempfile::TempDir,
    }

    const OK: &str = "{\"ok\":true}\n";

    /// It takes the request and never says anything.
    const HANGS: &str = "hangs";

    /// The same for a reply alone: the service lives, and what it gives the reply to does not.
    const REPLY_HANGS: &str = "reply hangs";

    type Seen = Arc<Mutex<Vec<Value>>>;

    fn serve(sock: &Path, seen: &Seen, says: &Arc<Mutex<&'static str>>) {
        let listener = tokio::net::UnixListener::bind(sock).unwrap();
        let (log, answer) = (seen.clone(), says.clone());
        tokio::spawn(async move {
            let mut hung = Vec::new();
            while let Ok((stream, _)) = listener.accept().await {
                let (read, mut write) = stream.into_split();
                let mut line = String::new();
                let _ = BufReader::new(read).read_line(&mut line).await;
                let asked: Value = serde_json::from_str(&line).unwrap();
                let reply = asked["op"] == "reply";
                log.lock().unwrap().push(asked);
                let says = *answer.lock().unwrap();
                if says == HANGS || (says == REPLY_HANGS && reply) {
                    hung.push(write);
                    continue;
                }
                let says = if says == REPLY_HANGS { OK } else { says };
                let _ = write.write_all(says.as_bytes()).await;
            }
        });
    }

    impl Session {
        async fn new() -> Session {
            let rig = Rig::new(true).await;
            let fleet = tempfile::tempdir().unwrap();
            let sock = fleet.path().join("c.sock");
            let seen = Seen::default();
            let says = Arc::new(Mutex::new(OK));
            serve(&sock, &seen, &says);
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
                prompts: self.rig.profiles.prompts(),
                session: &self.rig.sid,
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
                session: &self.rig.sid,
                dialog: "t1",
                answers: &answers,
                images: &[],
                image_dir: self.fleet.path().join("img"),
                one_text: false,
                shown: None,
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

        /// The session goes on with something else.
        async fn goes_on(&self) {
            // Its time tells it from what came before by the ms.
            tokio::time::sleep(Duration::from_millis(3)).await;
            self.rig.row(json!({"type": "assistant", "timestamp": now(),
                "message": {"content": [{"type": "text", "text": "Next."}]}}));
        }

        fn plan(&self, id: &str) {
            self.rig.row(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "ExitPlanMode", "input": {"plan": "1."}}]}}));
        }

        /// The hook beside the open plan `id`, once the agent has it.
        async fn plan_hook(&self, id: &str) -> tokio::net::UnixStream {
            let input = json!({"session_id": self.rig.sid, "transcript_path": self.rig.transcript,
                "hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode",
                "tool_input": {"plan": "1."}});
            let c = self.rig.again(&input, None).await;
            until(|| self.rig.reported().plan.is_some_and(|p| p.id == id)).await;
            c
        }

        /// The session does what the hook `c` beside the plan `id` was told. What that was.
        async fn takes(&self, id: &str, c: tokio::net::UnixStream) -> Option<String> {
            let said = heard(c).await;
            let answer: plan::Answer = serde_json::from_str(said.lines().last().unwrap()).unwrap();
            assert_eq!(answer.dialog, id);
            match &answer.refused {
                None => self.ended(id, APPROVED, 0),
                Some(words) => self.refuses(id, words),
            }
            answer.refused
        }

        fn refuses(&self, id: &str, words: &str) {
            self.rig.row(
                json!({"type": "user", "timestamp": now(), "message": {"content": [
                {"type": "tool_result", "is_error": true, "tool_use_id": id,
                 "content": plan::refusal(words)}]}}),
            );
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

    /// The session's process says that it is at `waits`, or works.
    fn stands(s: &Session, waits: Option<&str>) {
        let dir = s.rig.f.dir(1).join("sessions");
        std::fs::create_dir_all(&dir).unwrap();
        let status = waits.map_or("busy", |_| "waiting");
        let v = json!({"sessionId": s.rig.sid, "status": status, "waitingFor": waits});
        let file = dir.join(format!("{}.json", std::process::id()));
        std::fs::write(file, v.to_string()).unwrap();
    }

    /// The list of whoever sent it didn't have the prompt yet.
    #[tokio::test]
    async fn no_words_go_to_a_session_at_a_permission_prompt() {
        let s = Session::new().await;
        stands(&s, Some("permission prompt"));
        for text in ["yes", "/compact"] {
            let e = s.deliver(text, None).await.unwrap_err();
            assert_eq!(e.to_string(), AT_PROMPT);
        }
        // Sent again under its id until the prompt is answered: then it goes, once.
        for ago in [None, Some(5)] {
            let e = s.once("a", "Go on.", ago).await.unwrap_err();
            assert_eq!(e.to_string(), AT_PROMPT);
        }
        let images = [PastedImage {
            id: 1,
            ext: "png".into(),
            data: "aGk=".into(),
        }];
        let out = Outgoing {
            images: &images,
            ..s.out("[Image #1]", None)
        };
        let e = out.deliver(s.fleet.path(), None, None).await.unwrap_err();
        assert_eq!(e.to_string(), AT_PROMPT);
        let left = std::fs::read_dir(&out.image_dir).unwrap().count();
        assert_eq!(left, 0, "no image stays of a reply that didn't go");
        assert!(s.sent().is_empty());
        stands(&s, None);
        for _ in 0..2 {
            s.once("a", "Go on.", Some(9)).await.unwrap();
        }
        assert_eq!(s.sent(), ["Go on."]);
        // What it asks in a dialog is answered by words.
        stands(&s, Some("input needed"));
        s.deliver("Blue", None).await.unwrap();
        assert_eq!(s.sent(), ["Go on.", "Blue"]);
    }

    /// One of a subagent, which the owner has before them and the session doesn't show yet.
    #[tokio::test]
    async fn no_words_go_to_a_session_whose_hidden_prompt_waits_for_its_owner() {
        let s = Session::new().await;
        stands(&s, None);
        let prompts = s.rig.profiles.prompts();
        prompts.hold(&s.rig.sid, true);
        let e = s.deliver("yes", None).await.unwrap_err();
        assert_eq!(e.to_string(), AT_PROMPT);
        assert!(s.sent().is_empty());
        prompts.let_go(&s.rig.sid, false);
        s.deliver("yes", None).await.unwrap();
    }

    /// The answer to a question goes to its hook, past a prompt in front of it.
    #[tokio::test]
    async fn a_prompt_in_front_does_not_keep_a_question_from_its_answer() {
        let s = Session::new().await;
        let c = s.asks(json!([color()])).await;
        stands(&s, Some("permission prompt"));
        let session = async {
            let got: Value = serde_json::from_str(&heard(c).await).unwrap();
            s.answered(got["answers"].clone());
        };
        let (r, ()) = tokio::join!(s.deliver("Blue", None), session);
        r.unwrap();
        assert!(s.sent().is_empty());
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
            } else {
                s.goes_on().await;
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
        s.rig.f.sessions(1, &[("job1", &s.rig.sid, "/w/shop")]);
        let bin = s.rig.f.root().join("bin/claude.body");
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
        let tried = Tried::new("a", &s.rig.sid, "Go on.", now_ms());
        book.put("a", tried.clone()).unwrap();
        let e = s.once("a", "Go on.", Some(5)).await.unwrap_err();
        assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        assert!(s.sent().is_empty());
        let last = now_ms() - REPLY_DEADLINE.as_millis() as u64 - SETTLE_MS;
        let copy = true;
        let stopped = Tried {
            last,
            copy,
            ..tried
        };
        book.put("a", stopped).unwrap();
        s.goes_on().await;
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
            s.goes_on().await;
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

    impl Session {
        /// What Claude Code says that the session waits for.
        fn needs(&self, needs: &str) {
            let state = json!({"sessionId": self.rig.sid, "state": "blocked", "needs": needs});
            let file = self.rig.f.dir(1).join("jobs/job1/state.json");
            std::fs::write(file, state.to_string()).unwrap();
        }

        /// An answer another session passes on to the dialog `t1`.
        async fn passed_on(&self, answers: Value, images: &[PastedImage]) -> CommandResult {
            let answers: Vec<DialogAnswer> = serde_json::from_value(answers).unwrap();
            let all = Answers {
                cli: &self.cli,
                text: None,
                dialogs: self.rig.profiles.dialogs(),
                session: &self.rig.sid,
                dialog: "t1",
                answers: &answers,
                images,
                image_dir: self.fleet.path().join("img"),
                one_text: true,
                shown: None,
            };
            all.deliver(self.fleet.path(), None, None).await
        }
    }

    const AT_IT: &str = "answer: Which color?";

    fn blue() -> Value {
        json!([{"question": "Which color?", "picked": ["Blue"], "note": "a dark one"}])
    }

    /// With no hook beside it, a dialog of one question takes the answer as its text.
    #[tokio::test]
    async fn an_answer_passed_on_goes_into_a_dialog_of_one_question() {
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.needs(AT_IT);
        let session = async {
            until(|| !s.sent().is_empty()).await;
            s.answered(json!({"Which color?": "Blue — a dark one"}));
        };
        let (r, ()) = tokio::join!(s.passed_on(blue(), &[]), session);
        assert!(r.ok, "{r:?}");
        assert_eq!(s.sent(), ["Blue — a dark one"]);
        // Once more, and another one: neither goes.
        assert!(s.passed_on(blue(), &[]).await.ok);
        let red = json!([{"question": "Which color?", "picked": ["Red"]}]);
        let r = s.passed_on(red, &[]).await;
        assert_eq!(r.error.as_deref(), Some(ANSWERED_FIRST));
        assert_eq!(s.sent().len(), 1);

        // A hook has it before all that.
        let s = Session::new().await;
        s.needs(AT_IT);
        let c = s.asks(json!([color()])).await;
        let session = async {
            let got: Value = serde_json::from_str(&heard(c).await).unwrap();
            assert_eq!(got["notes"], json!({"Which color?": "a dark one"}));
            s.answered(got["answers"].clone());
        };
        let (r, ()) = tokio::join!(s.passed_on(blue(), &[]), session);
        assert!(r.ok && s.sent().is_empty(), "{r:?}");
    }

    /// The text would close the dialog with other questions unanswered, wait behind something, say
    /// something else than the answer, or reach the session as a message.
    #[tokio::test]
    async fn an_answer_passed_on_goes_nowhere_else() {
        let ok = |s: &Session| s.needs(AT_IT);
        let one = || json!([color()]);
        let mut size = color();
        size["question"] = json!("Which size?");
        let mut hidden = color();
        hidden["options"][0]["label"] = json!("Use xoxb-FAKE-0000-abc");
        // As it is shown, which is how an answer names it.
        let seen = peek::questions(&json!({"questions": [hidden]}));
        let label = &seen[0].options[0].label;
        assert!(label.contains(peek::HIDDEN), "{label}");
        let hides = json!([{"question": "Which color?", "picked": [label]}]);
        let command = json!([{"question": "Which color?", "words": "/clear"}]);
        let image = PastedImage {
            id: 1,
            ext: "png".into(),
            data: "b25l".into(),
        };
        let shows = json!([{"question": "Which color?", "words": "As in [Image #1]"}]);
        type Then<'a> = &'a dyn Fn(&Session);
        let cases: [(&str, Value, Value, &[PastedImage], Then); 8] = [
            ("several", json!([color(), size]), blue(), &[], &ok),
            ("in front", one(), blue(), &[], &|s| s.needs("approve Bash")),
            ("nothing said", one(), blue(), &[], &|_| ()),
            ("another open", one(), blue(), &[], &|s| {
                ok(s);
                s.rig.asks("t2", json!([color()]));
            }),
            ("hidden", json!([hidden]), hides, &[], &ok),
            ("a command", one(), command, &[], &ok),
            ("an image", one(), shows, &[image], &ok),
            ("does not run", one(), blue(), &[], &|s| {
                ok(s);
                *s.says.lock().unwrap() =
                    "{\"ok\":false,\"code\":\"ENOJOB\",\"error\":\"no job\"}\n";
                s.rig.f.sessions(1, &[("job1", &s.rig.sid, "/w/shop")]);
            }),
        ];
        for (what, questions, answers, images, then) in cases {
            let s = Session::new().await;
            s.rig.asks("t1", questions);
            then(&s);
            let r = s.passed_on(answers, images).await;
            assert_eq!(r.error.as_deref(), Some(NO_HOOK), "{what}");
            // The service was asked, and said that it doesn't run.
            assert_eq!(s.sent().is_empty(), what != "does not run", "{what}");
            let job = s.rig.f.dir(1).join("jobs/job1/state.json");
            let job = std::fs::read_to_string(job).unwrap();
            assert!(!job.contains("queuedPrompt"), "{what}");
        }
        // Answered in the session just before.
        let s = Session::new().await;
        s.rig.asks("t1", one());
        ok(&s);
        s.answered(json!({"Which color?": "Red"}));
        let r = s.passed_on(blue(), &[]).await;
        assert_eq!(r.error.as_deref(), Some(ANSWERED_FIRST));
        assert!(s.sent().is_empty());
    }

    /// A dialog that only the job's file has, with no hook beside it: one question takes its answer
    /// as text, from a view too, and several take none.
    #[tokio::test]
    async fn a_dialog_that_is_not_written_takes_one_text_or_none() {
        let id = |s: &Session| {
            let state = unwritten::state_file(&s.rig.transcript).unwrap();
            let state = unwritten::read(&state).unwrap();
            unwritten::of_session(&state, &s.rig.transcript).unwrap().id
        };
        let answers: Vec<DialogAnswer> = serde_json::from_value(blue()).unwrap();
        let pass = async |s: &Session, id: &str| {
            let all = Answers {
                cli: &s.cli,
                text: None,
                dialogs: s.rig.profiles.dialogs(),
                session: &s.rig.sid,
                dialog: id,
                answers: &answers,
                images: &[],
                image_dir: s.fleet.path().join("img"),
                one_text: true,
                shown: None,
            };
            all.deliver(s.fleet.path(), None, None).await
        };
        let s = Session::new().await;
        s.rig.waits_unwritten(&json!([color()]));
        let its = id(&s);
        let session = async {
            until(|| !s.sent().is_empty()).await;
            s.rig.asks("t1", json!([color()]));
            s.answered(json!({"Which color?": "Blue — a dark one"}));
        };
        let (r, ()) = tokio::join!(pass(&s, &its), session);
        assert!(r.ok, "{r:?}");
        assert!(pass(&s, &its).await.ok, "the same, sent again");
        assert_eq!(s.sent(), ["Blue — a dark one"]);

        let s = Session::new().await;
        s.rig.waits_unwritten(&json!([color()]));
        assert!(s.deliver("Blue", Some("unwritten:other")).await.is_err());
        s.deliver("Blue", Some(&id(&s))).await.unwrap();
        assert_eq!(s.sent(), ["Blue"]);

        let mut size = color();
        size["question"] = json!("Which size?");
        let s = Session::new().await;
        s.rig.waits_unwritten(&json!([color(), size]));
        let its = id(&s);
        let r = pass(&s, &its).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        let why = s.deliver("Blue", Some(&its)).await.unwrap_err();
        assert_eq!(why.to_string(), ONLY_THERE, "it is open still");
        s.needs("approve Bash");
        let state = unwritten::state_file(&s.rig.transcript).unwrap();
        let mut at = unwritten::read(&state).unwrap();
        at["tempo"] = json!("blocked");
        std::fs::write(&state, at.to_string()).unwrap();
        let why = s.deliver("Blue", Some(&its)).await.unwrap_err();
        assert_eq!(why.to_string(), IN_FRONT);
        assert!(s.sent().is_empty());
    }

    /// Nobody knows whether the text is there: that is said, and no second one goes.
    #[tokio::test]
    async fn a_text_that_may_be_in_the_dialog_is_not_sent_again() {
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.needs(AT_IT);
        *s.says.lock().unwrap() = "";
        for _ in 0..2 {
            let r = s.passed_on(blue(), &[]).await;
            assert_eq!(r.error.as_deref(), Some(ANSWER_UNSURE));
            *s.says.lock().unwrap() = OK;
        }
        assert_eq!(s.sent().len(), 1);
        s.answered(json!({"Which color?": "Blue — a dark one"}));
        assert!(s.passed_on(blue(), &[]).await.ok);
        assert_eq!(s.sent().len(), 1);

        // The owner answered in the session at that moment: the text may be a message there.
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.needs(AT_IT);
        let session = async {
            until(|| !s.sent().is_empty()).await;
            s.answered(json!({"Which color?": "Red"}));
        };
        let (r, ()) = tokio::join!(s.passed_on(blue(), &[]), session);
        assert_eq!(r.error.as_deref(), Some(ANSWER_UNSURE));
        // One refused by the service never went, and may go again.
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        s.needs(AT_IT);
        *s.says.lock().unwrap() = "{\"ok\":false,\"code\":\"EOTHER\",\"error\":\"no\"}\n";
        let r = s.passed_on(blue(), &[]).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        *s.says.lock().unwrap() = OK;
        let session = async {
            until(|| s.sent().len() == 2).await;
            s.answered(json!({"Which color?": "Blue — a dark one"}));
        };
        let (r, ()) = tokio::join!(s.passed_on(blue(), &[]), session);
        assert!(r.ok, "{r:?}");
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

    /// Approved and sent back through the hook of the plan that it names, and never as a message.
    #[tokio::test]
    async fn a_reply_to_a_plan_goes_to_that_plan_alone() {
        let s = Session::new().await;
        for (id, text) in [
            ("p1", "Yes, go ahead with the plan."),
            ("p2", "No, keep planning: tests first"),
            ("p3", "👎"),
        ] {
            s.plan(id);
            let c = s.plan_hook(id).await;
            let whole = || s.rig.profiles.dialogs().plans.whole(&s.rig.sid);
            assert_eq!(whole().map(|p| (p.id, p.cut)), Some((id.to_owned(), false)));
            // One for another plan, before or after it.
            let e = s.deliver("yes", Some("p0")).await.unwrap_err();
            assert_eq!(e.to_string(), crate::fleet::proto::MOVED_ON);
            let out = s.out(text, Some(id));
            let sent = out.deliver(s.fleet.path(), Some(id), None);
            let (sent, refused) = tokio::join!(sent, s.takes(id, c));
            sent.unwrap();
            assert_eq!(refused.as_deref(), (id != "p1").then_some(text));
            assert_eq!(whole(), None, "it is answered");
            // Sent again, as after a connection that broke; and by another view.
            let again = out.deliver(s.fleet.path(), Some(id), Some(50));
            again.await.unwrap();
            let e = s.deliver("yes", Some(id)).await.unwrap_err();
            assert_eq!(e.to_string(), crate::fleet::proto::MOVED_ON);
        }
        assert!(s.sent().is_empty());
    }

    /// The agent never heard that the plan took it: the session's transcript tells, by the words.
    #[tokio::test]
    async fn an_answer_that_a_plan_took_is_found_there() {
        let s = Session::new().await;
        for (id, text) in [
            ("p1", "Yes, go ahead."),
            ("p2", "Tests\nfirst"),
            ("p3", "?"),
        ] {
            s.plan(id);
            let tried = Tried::new(id, &s.rig.sid, text, now_ms());
            let given = true;
            let book = Replies::new(s.fleet.path());
            book.put(id, Tried { given, ..tried }).unwrap();
            match id {
                "p1" => s.ended(id, APPROVED, 0),
                _ => s.refuses(id, text),
            }
            let out = s.out(text, Some(id));
            out.deliver(s.fleet.path(), Some(id), Some(50))
                .await
                .unwrap();
        }
        assert!(s.sent().is_empty());
    }

    /// Whoever sent it is told, and nothing waits behind the plan.
    #[tokio::test]
    async fn a_reply_to_a_plan_without_its_hook_goes_nowhere() {
        use crate::fleet::proto::PLAN_ONLY_THERE;
        let s = Session::new().await;
        s.plan("p1");
        let e = s.deliver("yes", Some("p1")).await.unwrap_err();
        assert_eq!(e.to_string(), PLAN_ONLY_THERE);
        let images = [PastedImage {
            id: 1,
            ext: "png".into(),
            data: "aGk=".into(),
        }];
        let out = Outgoing {
            images: &images,
            ..s.out("Like this: [Image #1]", Some("p1"))
        };
        for ago in [None, Some(5)] {
            let e = out.deliver(s.fleet.path(), Some("a"), ago).await;
            assert_eq!(e.unwrap_err().to_string(), PLAN_ONLY_THERE);
        }
        assert_eq!(s.known("a"), Some(false));
        let left = std::fs::read_dir(&out.image_dir).unwrap().count();
        assert_eq!(left, 0, "no image stays of it");
        // Nor does a command, which is no word on the plan.
        let _c = s.plan_hook("p1").await;
        let e = s.deliver("/compact", Some("p1")).await.unwrap_err();
        assert_eq!(e.to_string(), AT_PROMPT);
        assert!(s.sent().is_empty());
    }

    /// As with a question: a session that does nothing waits at no plan.
    #[tokio::test]
    async fn a_session_that_does_nothing_has_no_plan_open() {
        use crate::fleet::agent::dialogs::{GONE, LOOK};
        use crate::fleet::proto::SessionStatus::{Idle, Waiting};
        let s = Session::new().await;
        s.plan("p1");
        let c = s.plan_hook("p1").await;
        for status in [Waiting, Idle] {
            s.rig.look(Some(status));
            assert!(s.rig.reported().plan.is_some(), "one look: {status:?}");
            tokio::time::sleep(GONE + LOOK).await;
        }
        s.rig.look(Some(Idle));
        let said = heard(c).await;
        assert!(said.ends_with("\"let_go\"\n"), "{said}");
        until(|| s.rig.reported().plan.is_none()).await;
    }

    /// Claude Code ended the process, or the machine restarted: the plan is open nowhere, and the words
    /// wake the session.
    #[tokio::test]
    async fn a_reply_to_a_plan_whose_process_ended_starts_the_session() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = "{\"ok\":true,\"present\":false,\"alive\":false}\n";
        s.rig.f.sessions(1, &[("job1", &s.rig.sid, "/w/shop")]);
        s.plan("p1");
        s.needs("approve plan");
        let e = s.deliver("yes", Some("p0")).await.unwrap_err();
        assert_eq!(e.to_string(), crate::fleet::proto::MOVED_ON);
        // A hook beside it says otherwise, whatever the service does.
        let c = s.plan_hook("p1").await;
        let (e, _) = tokio::join!(s.deliver("yes", Some("p1")), s.takes("p1", c));
        e.unwrap();
        assert!(s.sent().is_empty());
        s.plan("p2");
        s.deliver("No, smaller", Some("p2")).await.unwrap();
        assert_eq!(s.sent(), ["No, smaller"]);
    }

    /// The owner was faster in the session.
    #[tokio::test]
    async fn an_answer_that_comes_second_is_told_so() {
        let s = Session::new().await;
        for (id, text) in [("p1", "No, tests first"), ("p2", "yes"), ("p4", "no")] {
            s.plan(id);
            let c = s.plan_hook(id).await;
            let session = async {
                heard(c).await;
                match id {
                    "p1" => s.ended(id, APPROVED, 0),
                    // In Claude Code's own words, which have a "no" in them.
                    _ => s.rig.row(
                        json!({"type": "user", "timestamp": now(), "message": {"content": [
                        {"type": "tool_result", "is_error": true, "tool_use_id": id,
                         "content": format!("{REFUSED}Smaller, not this")}]}}),
                    ),
                }
            };
            let (e, ()) = tokio::join!(s.deliver(text, Some(id)), session);
            let e = e.unwrap_err().to_string();
            assert_eq!(e, crate::fleet::proto::MOVED_ON, "{id}");
        }
        // Answered there before a view did: the hook is let go.
        s.plan("p3");
        let c = s.plan_hook("p3").await;
        s.ended("p3", APPROVED, 0);
        assert!(heard(c).await.ends_with("\"let_go\"\n"));
        assert_eq!(s.rig.reported().plan, None);
    }

    /// A hook that comes back is for its own plan, also when another one says the same by now.
    #[tokio::test]
    async fn a_hook_waits_for_its_own_plan_and_no_other() {
        let s = Session::new().await;
        s.plan("p1");
        let c = s.plan_hook("p1").await;
        drop(c);
        until(|| s.rig.reported().plan.is_none()).await;
        s.refuses("p1", "Smaller");
        s.plan("p2");
        let mut input = json!({"session_id": s.rig.sid, "transcript_path": s.rig.transcript,
            "hook_event_name": "PermissionRequest", "tool_name": "ExitPlanMode",
            "tool_input": {"plan": "1."}});
        let c = s.rig.again(&input, Some("p1")).await;
        assert_eq!(heard(c).await, "\"let_go\"\n");
        // A subagent's plan is none of the session's.
        input["agent_id"] = json!("a1");
        let c = s.rig.again(&input, None).await;
        assert_eq!(heard(c).await, "\"let_go\"\n");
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
        s.goes_on().await;
        let again = s.once("a", "Go through the tests too", Some(50)).await;
        again.unwrap();
        assert_eq!(s.sent().len(), 2, "it was only tried");
    }

    /// Neither yes nor no, to a plan that was approved: it is over, unless the reply may have done it.
    #[tokio::test]
    async fn a_reply_to_an_approved_plan_is_not_unsure_for_ever() {
        let s = Session::new().await;
        s.plan("p1");
        let text = "Smaller steps would do.";
        let out = s.out(text, Some("p1"));
        let send = |ago| out.deliver(s.fleet.path(), Some("a"), ago);
        // No hook, so never handed over.
        send(None).await.unwrap_err();
        s.ended("p1", APPROVED, 0);
        let e = send(Some(50)).await.unwrap_err();
        assert_eq!(format!("{e:#}"), crate::fleet::proto::MOVED_ON);
        // One that nobody here knows of: first that isn't known, and after a while it is over.
        let other = |id, ago| out.deliver(s.fleet.path(), Some(id), Some(ago));
        let e = other("b", 5_000).await.unwrap_err();
        assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        let e = other("c", 60 * 60_000).await.unwrap_err();
        assert_eq!(format!("{e:#}"), crate::fleet::proto::MOVED_ON);
        assert!(s.sent().is_empty());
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

    /// The service answers, and what it gives a reply to doesn't: the copies would pile up there.
    #[tokio::test]
    async fn a_reply_that_hangs_is_not_sent_again_until_the_session_went_on() {
        let s = Session::new().await;
        *s.says.lock().unwrap() = REPLY_HANGS;
        for ago in [None, Some(5_000), Some(10_000)] {
            let e = s.once("a", "Go on.", ago).await.unwrap_err();
            assert!(format!("{e:#}").contains(REPLY_UNSURE), "{e:#}");
        }
        assert_eq!(s.sent(), ["Go on."]);
        // It got past where it would have taken it.
        *s.says.lock().unwrap() = OK;
        s.goes_on().await;
        s.once("a", "Go on.", Some(20_000)).await.unwrap();
        assert_eq!(s.sent().len(), 2);
    }

    #[tokio::test]
    async fn a_reply_that_hung_goes_again_to_a_new_service_or_after_a_while() {
        for restarts in [true, false] {
            let s = Session::new().await;
            *s.says.lock().unwrap() = "";
            s.once("a", "Go on.", None).await.unwrap_err();
            *s.says.lock().unwrap() = OK;
            s.once("a", "Go on.", Some(50)).await.unwrap_err();
            let book = Replies::new(s.fleet.path());
            let was = book.get("a").unwrap();
            let ago = |min: u64| Some(now_ms() - min * 60_000);
            if restarts {
                let sock = s.fleet.path().join("c.sock");
                std::fs::remove_file(&sock).unwrap();
                serve(&sock, &s.seen, &s.says);
            } else {
                // The service is older than the try, which was a while ago.
                let sock = s.fleet.path().join("c.sock");
                let touch = std::process::Command::new("touch")
                    .args(["-t", "202601010000"])
                    .arg(sock)
                    .status();
                assert!(touch.unwrap().success());
                let ended = ago(9);
                book.put(
                    "a",
                    Tried {
                        ended,
                        ..was.clone()
                    },
                )
                .unwrap();
                s.once("a", "Go on.", Some(50)).await.unwrap_err();
                let ended = ago(11);
                book.put("a", Tried { ended, ..was }).unwrap();
            }
            assert_eq!(s.sent().len(), 1, "{restarts}");
            s.once("a", "Go on.", Some(50)).await.unwrap();
            assert_eq!(s.sent().len(), 2, "{restarts}");
        }
    }

    /// The same words from before the dialog that it names.
    #[tokio::test]
    async fn a_reply_that_names_a_dialog_is_not_a_message_from_before_it() {
        let s = Session::new().await;
        s.showed("Yes.", Duration::from_secs(30));
        s.rig.row(
            json!({"type": "assistant", "timestamp": now(), "message": {"content": [
            {"type": "tool_use", "id": "p1", "name": "ExitPlanMode", "input": {"plan": "1."}}]}}),
        );
        let c = s.plan_hook("p1").await;
        let out = s.out("Yes.", Some("p1"));
        let sent = out.deliver(s.fleet.path(), Some("a"), Some(5_000));
        let (sent, refused) = tokio::join!(sent, s.takes("p1", c));
        sent.unwrap();
        assert_eq!(refused, None);
    }

    /// Ten minutes from its first try, wherever that was.
    #[tokio::test]
    async fn the_doubt_over_a_plan_ends_after_ten_minutes() {
        let s = Session::new().await;
        s.plan("p1");
        s.ended("p1", APPROVED, 0);
        let out = s.out("Smaller steps would do.", Some("p1"));
        let min = 60_000;
        for (id, ago, over) in [("a", 9 * min, false), ("b", 11 * min, true)] {
            let r = out.deliver(s.fleet.path(), Some(id), Some(ago)).await;
            let e = format!("{:#}", r.unwrap_err());
            assert_eq!(e == crate::fleet::proto::MOVED_ON, over, "elsewhere: {e}");
        }
        let book = Replies::new(s.fleet.path());
        for (id, ago, over) in [("c", 9 * min, false), ("d", 11 * min, true)] {
            let tried = Tried::new(id, &s.rig.sid, "Smaller steps would do.", now_ms() - ago);
            let ended = Some(tried.at + 5);
            let given = true;
            book.put(
                id,
                Tried {
                    ended,
                    given,
                    ..tried
                },
            )
            .unwrap();
            let r = out.deliver(s.fleet.path(), Some(id), Some(ago)).await;
            let e = format!("{:#}", r.unwrap_err());
            assert_eq!(e == crate::fleet::proto::MOVED_ON, over, "here: {e}");
        }
    }

    /// The hook had them, and nobody heard more: that is no less unsure for a full disk.
    #[tokio::test]
    async fn answers_that_cant_be_noted_are_unsure_where_the_dialog_may_have_them() {
        let s = Session::new().await;
        s.rig.asks("t1", json!([color()]));
        let book = Replies::new(s.fleet.path());
        let given = true;
        let tried = Tried::new("a", &s.rig.sid, "", now_ms());
        book.put("a", Tried { given, ..tried }).unwrap();
        std::fs::remove_file(s.fleet.path().join("replies.lock")).unwrap();
        std::fs::create_dir(s.fleet.path().join("replies.lock")).unwrap();
        let picked = [("Which color?", "Red")];
        let r = s.answers(Some("a"), &picked).await;
        assert_eq!(r.error.as_deref(), Some(ANSWER_UNSURE));
        let r = s.answers(Some("b"), &picked).await;
        assert!(r.error.unwrap().contains("keep replies.json"));
    }

    /// Then the text is asked for, which knows where else to look.
    #[tokio::test]
    async fn answers_for_a_session_with_no_transcript_go_as_text() {
        let s = Session::new().await;
        std::fs::remove_file(&s.rig.transcript).unwrap();
        let r = s.answers(Some("a"), &[("Which color?", "Red")]).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
    }

    impl Session {
        /// The owner's answer `label` to `question`, which they were shown as this machine has it.
        async fn as_seen(
            &self,
            (id, dialog): (&str, &str),
            question: &Value,
            label: &str,
            tried_ago: Option<u64>,
        ) -> CommandResult {
            let shown: Vec<Shown> = vec![serde_json::from_value(question.clone()).unwrap()];
            let answers = [DialogAnswer {
                question: shown[0].question.clone(),
                picked: vec![label.into()],
                ..DialogAnswer::default()
            }];
            let all = Answers {
                cli: &self.cli,
                text: None,
                dialogs: self.rig.profiles.dialogs(),
                session: &self.rig.sid,
                dialog,
                answers: &answers,
                images: &[],
                image_dir: self.fleet.path().join("img"),
                one_text: false,
                shown: Some(&shown),
            };
            all.deliver(self.fleet.path(), Some(id), tried_ago).await
        }
    }

    fn is(r: &CommandResult, why: &str) -> bool {
        r.error.as_deref().is_some_and(|e| e.starts_with(why))
    }

    #[tokio::test]
    async fn what_was_shown_goes_into_the_dialog_that_asks_it_and_once() {
        let s = Session::new().await;
        s.needs(AT_IT);
        let c = s.asks(json!([color()])).await;
        let session = async {
            let got: Value = serde_json::from_str(&heard(c).await).unwrap();
            s.answered(got["answers"].clone());
        };
        let at = ("a", "t1");
        let q = color();
        let (r, ()) = tokio::join!(s.as_seen(at, &q, "Blue", None), session);
        assert!(r.ok, "{r:?}");
        // Again, and without a note of it.
        assert!(s.as_seen(at, &q, "Blue", Some(9)).await.ok);
        assert!(s.as_seen(("b", "t1"), &q, "Blue", Some(9)).await.ok);
        // Another answer, and its id for another dialog: that note says nothing of it.
        assert!(is(
            &s.as_seen(("c", "t1"), &q, "Red", None).await,
            ANSWERED_FIRST
        ));
        s.rig.asks("t2", json!([color()]));
        assert!(is(
            &s.as_seen(("a", "t2"), &q, "Blue", None).await,
            BAD_ANSWER
        ));
        assert!(s.sent().is_empty());
    }

    /// Whatever the sender says of an earlier try, and with a hook that would take it.
    #[tokio::test]
    async fn other_words_than_were_shown_are_refused_on_every_try() {
        use crate::fleet::proto::NOT_AS_SHOWN;
        let s = Session::new().await;
        s.needs(AT_IT);
        let c = s.asks(json!([color()])).await;
        let mut other = color();
        other["options"][0]["description"] = json!("Something it doesn't say");
        for ago in [None, Some(5), Some(500_000)] {
            let r = s.as_seen(("a", "t1"), &other, "Blue", ago).await;
            assert!(is(&r, NOT_AS_SHOWN), "{ago:?}: {r:?}");
        }
        // The hook still waits, for the right one.
        let session = async {
            let got: Value = serde_json::from_str(&heard(c).await).unwrap();
            s.answered(got["answers"].clone());
        };
        let q = color();
        let (r, ()) = tokio::join!(s.as_seen(("b", "t1"), &q, "Blue", None), session);
        assert!(r.ok && s.sent().is_empty(), "{r:?}");
    }

    /// Never as a text, though the dialog has one question; and unsure where it may be in.
    #[tokio::test]
    async fn without_a_hook_what_was_shown_goes_nowhere() {
        let s = Session::new().await;
        s.needs(AT_IT);
        s.rig.asks("t1", json!([color()]));
        let q = color();
        assert!(is(&s.as_seen(("a", "t1"), &q, "Blue", None).await, NO_HOOK));
        // It waits still, so nothing of an earlier try is in.
        assert!(is(
            &s.as_seen(("a", "t1"), &q, "Blue", Some(9)).await,
            NO_HOOK
        ));
        // But for one that a hook took just now.
        let book = Replies::new(s.fleet.path());
        let noted = |ago: u64| {
            let mut t = Tried::new("b", &s.rig.sid, "", now_ms() - ago);
            (t.given, t.named, t.ended) = (true, Some("t1".into()), Some(now_ms() - ago));
            book.put("b", t).unwrap();
        };
        noted(5_000);
        for _ in 0..2 {
            let r = s.as_seen(("b", "t1"), &q, "Blue", Some(9)).await;
            assert!(is(&r, ANSWER_UNSURE), "{r:?}");
        }
        let ended = book.get("b").unwrap().ended.unwrap();
        assert!(now_ms() - ended >= 5_000, "asking doesn't put it off");
        noted(MAY_STILL_TAKE_MS + 1);
        assert!(is(
            &s.as_seen(("b", "t1"), &q, "Blue", Some(9)).await,
            NO_HOOK
        ));
        assert!(s.sent().is_empty());
    }

    impl Session {
        /// Notes that reply `id` was given to `dialog` this long ago, with an end nobody knows.
        fn may_have(&self, id: &str, dialog: &str, ago: u64) {
            let mut t = Tried::new(id, &self.rig.sid, "", now_ms() - ago);
            (t.given, t.named, t.ended) = (true, Some(dialog.into()), Some(now_ms() - ago));
            Replies::new(self.fleet.path()).put(id, t).unwrap();
        }
    }

    /// The same press may come under another id, and what may have it is the dialog.
    #[tokio::test]
    async fn a_press_that_may_be_in_is_no_surer_under_another_id() {
        use crate::fleet::proto::{MOVED_ON, NOT_AS_SHOWN};
        let q = color();
        let mut other = color();
        other["options"][0]["description"] = json!("Something it doesn't say");
        for (ago, open, gone) in [
            (5_000, [ANSWER_UNSURE; 2], ANSWER_UNSURE),
            (
                MAY_STILL_TAKE_MS + 1,
                [NO_HOOK, NOT_AS_SHOWN],
                ANSWER_UNSURE,
            ),
            (DOUBT_MS + 1, [NO_HOOK, NOT_AS_SHOWN], MOVED_ON),
        ] {
            let s = Session::new().await;
            s.needs(AT_IT);
            s.rig.asks("t1", json!([color()]));
            s.may_have("a", "t1", ago);
            s.may_have("z", "t9", 1);
            // No hook waits; then one does, beside a dialog that says something else.
            for _ in 0..2 {
                let r = s.as_seen(("b", "t1"), &q, "Blue", None).await;
                assert!(is(&r, open[0]), "{ago}: {r:?}");
            }
            let mut input = s.rig.input();
            input["tool_input"]["questions"] = json!([color()]);
            let _c = s.rig.hook(&input).await;
            until(|| s.rig.marked().as_deref() == Some("t1")).await;
            for _ in 0..2 {
                let r = s.as_seen(("c", "t1"), &other, "Blue", None).await;
                assert!(is(&r, open[1]), "{ago}: {r:?}");
            }
            // One that isn't open, nor answered as far as can be seen.
            s.may_have("d", "t7", ago);
            for id in ["d", "e", "e"] {
                let r = s.as_seen((id, "t7"), &q, "Blue", None).await;
                assert!(is(&r, gone), "{ago} {id}: {r:?}");
            }
            // Nothing says that this one was ever given.
            let r = s.as_seen(("f", "t8"), &q, "Blue", Some(5)).await;
            assert!(is(&r, MOVED_ON), "{r:?}");
        }
    }

    /// A stand-in's file says that the session goes on before the transcript has the answer.
    #[tokio::test]
    async fn an_answer_that_a_hook_just_took_is_not_too_late_for_a_dialog_not_written() {
        let s = Session::new().await;
        s.rig.waits_unwritten(&json!([color()]));
        let mut input = s.rig.input();
        input["tool_input"]["questions"] = json!([color()]);
        let c = s.rig.hook(&input).await;
        until(|| s.rig.marked().is_some()).await;
        let id = s.rig.marked().unwrap();
        assert!(unwritten::is_stand_in(&id));
        let q = color();
        let session = async {
            heard(c).await;
            let state = json!({"sessionId": s.rig.sid, "state": "working", "tempo": "active"});
            std::fs::write(s.rig.state_file(), state.to_string()).unwrap();
        };
        let (first, ()) = tokio::join!(s.as_seen(("a", &id), &q, "Blue", None), session);
        assert!(is(&first, ANSWER_UNSURE), "{first:?}");
        for try_as in ["a", "b"] {
            let r = s.as_seen((try_as, &id), &q, "Blue", Some(9)).await;
            assert!(is(&r, ANSWER_UNSURE), "{try_as}: {r:?}");
        }
    }

    #[tokio::test]
    async fn other_words_never_count_as_the_answer_that_is_in_or_on_its_way() {
        let mut other = color();
        other["options"][0]["description"] = json!("Something it doesn't say");
        let s = Session::new().await;
        s.needs(AT_IT);
        let c = s.asks(json!([color()])).await;
        let q = color();
        let session = async {
            let got: Value = serde_json::from_str(&heard(c).await).unwrap();
            // The hook has it, and the transcript doesn't yet.
            let late = s.as_seen(("b", "t1"), &other, "Blue", None);
            let write = async {
                tokio::time::sleep(Duration::from_millis(300)).await;
                s.answered(got["answers"].clone());
            };
            let (r, ()) = tokio::join!(late, write);
            assert!(is(&r, ANSWER_UNSURE), "{r:?}");
        };
        let (r, ()) = tokio::join!(s.as_seen(("a", "t1"), &q, "Blue", None), session);
        assert!(r.ok, "{r:?}");
        let r = s.as_seen(("c", "t1"), &other, "Blue", None).await;
        assert!(is(&r, ANSWERED_FIRST), "{r:?}");
    }

    #[tokio::test]
    async fn without_a_transcript_nobody_says_that_nothing_arrived() {
        use crate::fleet::proto::MOVED_ON;
        use std::os::unix::fs::PermissionsExt;
        for gone in [true, false] {
            let s = Session::new().await;
            s.needs(AT_IT);
            s.rig.asks("t1", json!([color()]));
            if gone {
                std::fs::remove_file(&s.rig.transcript).unwrap();
            } else {
                let no = std::fs::Permissions::from_mode(0o000);
                std::fs::set_permissions(&s.rig.transcript, no).unwrap();
                if std::fs::File::open(&s.rig.transcript).is_ok() {
                    continue; // root reads everything
                }
            }
            let q = color();
            let r = s.as_seen(("a", "t1"), &q, "Blue", None).await;
            assert!(is(&r, NO_HOOK), "{gone}: {r:?}");
            let r = s.as_seen(("b", "t1"), &q, "Blue", Some(9)).await;
            assert!(is(&r, ANSWER_UNSURE), "{gone}: {r:?}");
            s.may_have("c", "t1", 5_000);
            let r = s.as_seen(("d", "t1"), &q, "Blue", None).await;
            assert!(is(&r, ANSWER_UNSURE), "{gone}: {r:?}");
            // And not for ever.
            let r = s.as_seen(("e", "t2"), &q, "Blue", Some(DOUBT_MS + 1)).await;
            assert!(is(&r, MOVED_ON), "{gone}: {r:?}");
        }
    }
}
