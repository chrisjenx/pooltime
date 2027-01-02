//! Answers to a session's question dialog, question by question.
//!
//! Claude Code runs the pooltime plugin's hook (`pooltime agent dialog-hook`) beside an open
//! `AskUserQuestion` dialog, which stays usable. The hook hands its input to the agent over
//! [`socket`] and waits. The agent finds the dialog's id in the session's transcript, keeps the
//! hook until an answer for that very dialog comes ([`Dialogs::answer`]), and lets it go, with no
//! answer, once the dialog was answered elsewhere: Claude Code tells the hook nothing of that. A
//! hook that is let go prints nothing, which leaves the dialog as it is. Two signs tell that it was: the
//! transcript, and that the session does nothing by Claude Code's own word ([`Rest`]).
//!
//! A hook outlives this agent: when the connection ends without a [`Word::LetGo`], the agent stopped
//! (an update, say), and the hook comes back to the next one ([`Hello::again`]). So does one beside a
//! permission prompt.
//!
//! The transcript has an open dialog only because the plugin has a `PreToolUse` hook for the tool
//! too (one that does nothing): without any, Claude Code 2.1.358 writes it once it is answered.
//!
//! Now and then the transcript doesn't have it all the same. The hook is then kept for the dialog that
//! the job's `state.json` has ([`unwritten`]), and once the call is written, for that.
//!
//! The socket is this user's alone: it is in the fleet folder (0700), only its owner may open it
//! (0600), and a caller of another user is turned away. What goes over it is never logged.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use pooltime_plugin::{OpenQuestion, Question};
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, Notify};

use super::profiles::ProfileSet;
use super::prompts::Asked;
use crate::fleet::claude::peek::{self, DialogDone, DialogRows};
use crate::fleet::claude::unwritten;
use crate::fleet::dialog::{self, DialogAnswer, Given, Said};
use crate::fleet::prompt;
use crate::fleet::proto::{
    CommandResult, PastedImage, SessionInfo, SessionStatus, ANSWERED_FIRST, ANSWER_UNSURE,
    BAD_ANSWER, MAY_BE_ANSWERED, MOVED_ON, NOT_AS_SHOWN, NO_HOOK, OLD_HOOK, STOPPED_FOR_MOVE,
};

/// The most a hook's line may be, either way (Claude Code's own limit on the questions is far
/// below).
pub const MAX_LINE: u64 = 1 << 20;
/// How long a hook may take to say what it is for.
const HELLO: Duration = Duration::from_secs(5);
/// How long the transcript, or the job's file, may take to show the dialog a hook was started for.
/// Something else may be in front of it meanwhile, which is what that file says then.
pub const FIND: Duration = Duration::from_secs(10 * 60);
/// How long a dialog that is not in the transcript has to be gone from the job's file to be over: that may
/// be between two things the session waits for.
pub const GONE: Duration = if cfg!(test) {
    Duration::from_millis(100)
} else {
    Duration::from_secs(5)
};
/// How often the transcript is looked at while a hook waits (only read when it changed).
pub(super) const LOOK: Duration = if cfg!(test) {
    Duration::from_millis(20)
} else {
    Duration::from_millis(700)
};
/// How long the session may take to go on once the hook printed its answer.
pub(super) const CONFIRM: Duration = Duration::from_secs(10);
/// How often a hook beside a permission prompt hears that this agent is still at it: it may hide the
/// prompt, and goes when it hears nothing for [`SILENT`].
const BEAT: Duration = if cfg!(test) {
    Duration::from_millis(50)
} else {
    Duration::from_secs(3)
};
/// How long such a hook waits for the next word.
pub const SILENT: Duration = if cfg!(test) {
    Duration::from_millis(400)
} else {
    Duration::from_secs(10)
};
/// What a hook beside a permission prompt says, on a line, right before it gives Claude Code the
/// answer it was handed. One that ends without it used none.
pub const PRINTS: &str = "prints\n";
/// How long an answer that a hook has is waited for before the dialog counts as having no hook: a
/// second answer meanwhile would be one too many.
const HANDED: Duration = Duration::from_secs(30);
/// Hooks served at once. One more is let go: its dialog takes one text, as without a hook.
const MAX_HOOKS: usize = 256;

/// Where the agent of `fleet_dir` listens for the hooks.
pub fn socket(fleet_dir: &Path) -> PathBuf {
    fleet_dir.join("hook.sock")
}

/// The socket for a hook to connect to: this user's own, in a folder that no other user can put one
/// in ([`bind`] makes no other).
pub fn own_socket(fleet_dir: &Path) -> Option<PathBuf> {
    use std::os::unix::fs::{FileTypeExt, MetadataExt};
    let path = socket(fleet_dir);
    let at = std::fs::symlink_metadata(&path).ok()?;
    let own = at.file_type().is_socket() && at.uid() == crate::fsutil::uid();
    (own && private(fleet_dir)).then_some(path)
}

/// Which socket is at `path`: each agent makes its own.
pub fn which_socket(path: &Path) -> Option<(u64, i64, i64)> {
    use std::os::unix::fs::MetadataExt;
    let at = std::fs::symlink_metadata(path).ok()?;
    // An inode alone is used again.
    Some((at.ino(), at.mtime(), at.mtime_nsec()))
}

/// Whether only this user gets into the fleet folder: by itself, or as the pooltime home around it
/// is private, whatever an older version made of this one.
fn private(fleet_dir: &Path) -> bool {
    use crate::fsutil::is_private_dir;
    is_private_dir(fleet_dir) || fleet_dir.parent().is_some_and(is_private_dir)
}

/// What a hook says first, on one line. The answer is one line too: a [`Given`], or a
/// [`prompt::Verdict`] beside a permission prompt. There an empty line comes at once, and again every
/// [`BEAT`], until then, and the hook says [`PRINTS`] before it uses the answer.
#[derive(Debug, Serialize, Deserialize)]
pub struct Hello {
    /// Claude Code's input to the hook, as it is.
    pub hook: Value,
    /// It is beside a permission prompt and says [`PRINTS`]. One of an older pooltime doesn't, so what it
    /// does with an answer couldn't be told, and it drops the owner's words: it is let go at once.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub says: bool,
    /// It comes back when this agent stops, so it is told each [`Word`]. One of an older pooltime
    /// takes any line but the answer for the end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// The dialog it is beside, where it knows that from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
    /// What the agent before this one gave it to keep ([`Word::Kept`]).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub kept: Option<Value>,
    /// It takes a [`Closed`]. One of an older pooltime would end at that and leave the dialog open with
    /// nothing beside it.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub closes: bool,
}

/// What a hook beside a question is handed in place of the answers, on a line: the dialog closes with
/// this message to the session, and nobody answered it ([`dialog::closed`]).
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(deny_unknown_fields)]
pub struct Closed {
    pub closed: String,
}

/// What a hook that comes back ([`Hello::again`]) is told, on a line, besides the answer. A connection that ends without the answer or [`Word::LetGo`] was cut off: the
/// agent stopped. An older agent says neither, whatever ends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Word {
    /// It waits beside this dialog.
    Beside(String),
    /// It waits beside its permission prompt, and gives the next agent this
    /// ([`super::prompts::Kept`]).
    Kept(Value),
    /// There is nothing to wait for here: it is not to come back.
    LetGo,
}

/// A second sign that what a hook waits beside is over, which doesn't come from the transcript: the
/// session does nothing and waits for nobody, by Claude Code's own word ([`SessionStatus::Idle`]). At a
/// dialog or a plan it says `waiting`. The transcript can be misread, and the hook would wait for hours
/// then and keep back what the owner writes.
#[derive(Default)]
pub(super) struct Rest {
    since: Option<Instant>,
    /// A later look found that it has lasted for [`GONE`].
    lasted: bool,
    /// Told then.
    over: Arc<Notify>,
}

impl Rest {
    /// The session's process says `status` now.
    pub(super) fn saw(&mut self, status: Option<SessionStatus>) {
        if status != Some(SessionStatus::Idle) {
            (self.since, self.lasted) = (None, false);
            return;
        }
        match self.since {
            None => self.since = Some(Instant::now()),
            Some(since) if since.elapsed() >= GONE => {
                self.lasted = true;
                self.over.notify_one();
            }
            Some(_) => {}
        }
    }

    /// Whether the session has done nothing for [`GONE`]. One look doesn't tell, however long ago: it may be
    /// from right before the dialog came up, and the listings since then may have failed.
    pub(super) fn rests(&self) -> bool {
        self.lasted
    }

    pub(super) fn over(&self) -> Arc<Notify> {
        self.over.clone()
    }
}

/// Which of `sessions` a hook's `session` is: the one with that id, or else one that had it before. Another
/// session may have gone on from it, and has the id among its own.
pub(super) fn row_of(sessions: &[SessionInfo], session: &str) -> Option<usize> {
    let own = sessions.iter().position(|s| s.session_id == session);
    own.or_else(|| sessions.iter().position(|s| s.is(session)))
}

/// A hook that waits beside a dialog.
struct Held {
    /// Which hook: a dialog may get a second one, which then has it.
    hook: u64,
    /// As the fleet names the session.
    session: String,
    /// The dialog's questions as the tool was called with, and as a view is shown them.
    raw: Value,
    shown: Vec<Question>,
    /// Whose answer it was given.
    by: Option<String>,
    /// As its [`Hello`]'s.
    closes: bool,
    /// What it was given closes the dialog, and is nobody's answer.
    closing: bool,
    /// Gone once an answer was taken: the first one counts.
    give: Option<oneshot::Sender<Taken>>,
    /// `None` beside a dialog of a subagent, whose session may do nothing meanwhile.
    rest: Option<Rest>,
}

impl Held {
    /// [`Dialogs::fill`], for the dialog `id` that this one is beside.
    fn fill(&self, id: &str, question: &mut Option<OpenQuestion>) {
        let its = |q: &&mut OpenQuestion| q.tool_use_id == id && unwritten::is_stand_in(id);
        if let Some(q) = question.as_mut().filter(its) {
            q.questions = self.shown.clone();
        }
    }
}

/// A dialog whose hook went off with an answer lately.
struct Handed {
    by: Option<String>,
    /// As in [`Held`].
    closing: bool,
    session: String,
    raw: Value,
    shown: Vec<Question>,
    at: Instant,
}

/// An answer on its way to a hook, and where to say that the hook has it.
type Taken = (Say, oneshot::Sender<()>);

/// What a hook is handed.
#[derive(Serialize)]
#[serde(untagged)]
enum Say {
    Answer(Given),
    Close(Closed),
}

/// The hooks waiting on this machine, by their dialog's id.
#[derive(Default)]
pub struct Dialogs {
    held: Mutex<HashMap<String, Held>>,
    handed: Mutex<HashMap<String, Handed>>,
    hooks: AtomicU64,
    /// Those beside a plan.
    pub plans: super::plans::Plans,
    listening: AtomicBool,
}

impl std::fmt::Debug for Dialogs {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Dialogs({} waiting)", self.held().len())
    }
}

impl Dialogs {
    fn held(&self) -> MutexGuard<'_, HashMap<String, Held>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn handed(&self) -> MutexGuard<'_, HashMap<String, Handed>> {
        let mut all = self.handed.lock().unwrap_or_else(|e| e.into_inner());
        all.retain(|_, h| h.at.elapsed() < HANDED);
        all
    }

    /// The questions of the dialog `id`, when it was given an answer that the session has not
    /// shown yet.
    fn on_its_way(&self, id: &str) -> Option<(Value, Vec<Question>)> {
        if let Some(h) = self.held().get(id) {
            return h.give.is_none().then(|| (h.raw.clone(), h.shown.clone()));
        }
        let handed = self.handed();
        handed.get(id).map(|h| (h.raw.clone(), h.shown.clone()))
    }

    /// Whether what is on its way to the dialog `id` closes it. `None`: nothing is.
    fn closes_now(&self, id: &str) -> Option<bool> {
        if let Some(h) = self.held().get(id) {
            return h.give.is_none().then_some(h.closing);
        }
        self.handed().get(id).map(|h| h.closing)
    }

    /// The dialog of `session` that takes one text as its answer, by its id and its only question:
    /// the one a hook waits beside. Also one that has an answer which the session has not shown
    /// yet, where that is the reply `by`, sent again, or where `named` says that it is for that
    /// very dialog. Any other reply is a message of its own by then. `None` when there is another
    /// number of dialogs or questions, or when it is not the one that is `named`.
    pub fn only_question(
        &self,
        session: &str,
        named: Option<&str>,
        by: &str,
    ) -> Option<(String, Question)> {
        let meant =
            |id: &str, theirs: &Option<String>| named == Some(id) || theirs.as_deref() == Some(by);
        let mut at: Vec<(String, Vec<Question>)> = {
            let held = self.held();
            let its = held.iter().filter(|(_, h)| h.session == session);
            its.filter(|(id, h)| h.give.is_some() || meant(id, &h.by))
                .map(|(id, h)| (id.clone(), h.shown.clone()))
                .collect()
        };
        if at.is_empty() {
            let handed = self.handed();
            let its = handed.iter().filter(|(_, h)| h.session == session);
            at.extend(
                its.filter(|(id, h)| meant(id, &h.by))
                    .map(|(id, h)| (id.clone(), h.shown.clone())),
            );
        }
        match (at.pop(), at.pop()) {
            (Some((id, mut questions)), None)
                if questions.len() == 1 && named.is_none_or(|n| n == id) =>
            {
                Some((id, questions.remove(0)))
            }
            _ => None,
        }
    }

    /// Whether a hook waits beside a dialog or a plan of `session`, or was given its answer just now.
    pub(super) fn any(&self, session: &str) -> bool {
        self.held().values().any(|h| h.session == session)
            || self.handed().values().any(|h| h.session == session)
            || self.plans.any(session)
    }

    /// Whether the dialog `id` was given the answer of the reply `by`.
    pub fn was_given(&self, id: &str, by: &str) -> bool {
        if let Some(h) = self.held().get(id) {
            return h.by.as_deref() == Some(by);
        }
        let handed = self.handed();
        handed.get(id).is_some_and(|h| h.by.as_deref() == Some(by))
    }

    /// Whether hooks can reach this agent.
    pub fn listening(&self) -> bool {
        self.listening.load(Ordering::Relaxed)
    }

    /// Look what the processes of `sessions` say of themselves: where one does nothing, no dialog or plan
    /// of it is open, whatever its transcript seems to say ([`Rest`]). Not those of the `failed` profiles
    /// (by the `default` one's id where a session has none): their listing is an old one, and knows
    /// nothing of a dialog that came up since.
    pub fn look(&self, sessions: &[SessionInfo], failed: &[String], default: &str) {
        let status = |session: &str| {
            let s = &sessions[row_of(sessions, session)?];
            let profile = s.profile.as_deref().unwrap_or(default);
            (!failed.iter().any(|f| f == profile)).then_some(s.status)
        };
        let (mut held, mut plans) = (self.held(), self.plans.held());
        let its = held.values_mut().map(|h| (&h.session, &mut h.rest));
        let all = its.chain(plans.values_mut().map(|h| (&h.session, &mut h.rest)));
        for (session, rest) in all {
            if let (Some(rest), Some(status)) = (rest, status(session)) {
                rest.saw(status);
            }
        }
    }

    /// Say on each session which dialog of it a hook waits beside: one of them where hooks wait
    /// beside several, and that there are several.
    pub fn mark(&self, sessions: &mut [SessionInfo]) {
        self.plans.mark(sessions);
        let held = self.held();
        let rests = |h: &Held| h.rest.as_ref().is_some_and(Rest::rests);
        for (id, h) in (held.iter()).filter(|(_, h)| h.give.is_some() && !rests(h)) {
            if let Some(s) = row_of(sessions, &h.session).map(|i| &mut sessions[i]) {
                s.dialogs |= s.dialog_hook.replace(id.clone()).is_some();
                h.fill(id, &mut s.question);
            }
        }
    }

    /// Give `question` all that the hook beside it knows of it, where it is not in the transcript.
    pub fn fill(&self, question: &mut Option<OpenQuestion>) {
        let id = question.as_ref().map(|q| q.tool_use_id.clone());
        let held = self.held();
        if let Some((id, h)) = id.and_then(|id| held.get_key_value(&id)) {
            h.fill(id, question);
        }
    }

    /// Whether a hook waits beside the dialog `id`, or did until it was given an answer just now.
    fn has(&self, id: &str) -> bool {
        self.held().contains_key(id) || self.handed().contains_key(id)
    }

    /// Answer the dialog `id` of `session`, which has its transcript at `transcript`: to the hook that
    /// waits beside it, once it is made sure that this dialog is the open one. Says so when it was
    /// answered in the session first, also while the answer was on its way. `by`: whose it is. What
    /// the owner was shown is compared with the very questions that the hook answers.
    pub async fn answer<'a>(
        &self,
        session: &str,
        transcript: &Path,
        id: &str,
        said: impl Into<Said<'a>>,
        images: &[PastedImage],
        (image_dir, by): (&Path, Option<&str>),
    ) -> CommandResult {
        let said = said.into();
        if crate::fleet::claude::lock::refuse_reply_if_stopped(&[session]).is_err() {
            return CommandResult::err(STOPPED_FOR_MOVE);
        }
        let rows = read(transcript).await;
        let Some(rows) = rows else {
            return CommandResult::err(NO_HOOK);
        };
        // The call may be written by now, or its hook be kept under the id from before that.
        let real = rows.real(id);
        let id = if self.has(id) { id } else { real };
        if let Some(d) = rows.done.iter().find(|d| d.id == real) {
            // The same answer, sent again because nobody heard that it got in.
            let shown = peek::questions(&serde_json::json!({"questions": d.raw}));
            let given = said.of(&d.raw, &shown);
            return match given.and_then(|a| dialog::given(&d.raw, &shown, &a)) {
                Ok(given) if d.was(&given) => took(),
                _ => CommandResult::err(ANSWERED_FIRST),
            };
        }
        let bad = |why: String| {
            let what = if said.shown.is_some() {
                NOT_AS_SHOWN
            } else {
                BAD_ANSWER
            };
            CommandResult::err(format!("{what}: {why}"))
        };
        if let Some((raw, shown)) = self.on_its_way(id) {
            // An answer went in already: whether it is this one shows in the session.
            let given = said.of(&raw, &shown);
            return match given.and_then(|a| dialog::given(&raw, &shown, &a)) {
                Ok(given) => confirmed(transcript, id, &given, CONFIRM).await,
                // It may be this owner's all the same, sent before.
                Err(_) if said.shown.is_some() => CommandResult::err(ANSWER_UNSURE),
                Err(why) => bad(why),
            };
        }
        // Not before that: a dialog that isn't written is over for the job's file as soon as its hook
        // has the answer. With something in front of it that can't be told, and its hook knows.
        if is_open(transcript, &rows, real).await == Some(false) {
            return CommandResult::err(MOVED_ON);
        }
        let (given, give) = {
            let mut held = self.held();
            let Some(h) = held.get_mut(id) else {
                return CommandResult::err(NO_HOOK);
            };
            if h.give.is_none() {
                return CommandResult::err(ANSWERED_FIRST);
            }
            // Before the images are saved, and before the answer counts as taken.
            let answers = match said.of(&h.raw, &h.shown) {
                Ok(a) => a,
                Err(why) => return bad(why),
            };
            if let Err(why) = dialog::places(&h.shown, &answers) {
                return bad(why);
            }
            let given = with_images(&answers, images, image_dir)
                .and_then(|answers| dialog::given(&h.raw, &h.shown, &answers));
            match given {
                Ok(g) => {
                    h.by = by.map(str::to_owned);
                    (g, h.give.take())
                }
                Err(why) => return bad(why),
            }
        };
        let (told, has) = oneshot::channel();
        let sent = give.is_some_and(|g| g.send((Say::Answer(given.clone()), told)).is_ok());
        if !sent || has.await.is_err() {
            // It ended meanwhile, with nothing printed.
            return CommandResult::err(NO_HOOK);
        }
        confirmed(transcript, id, &given, CONFIRM).await
    }

    /// Close the dialog `id` of `session`, which has its transcript at `transcript`, as no longer needed
    /// for the reason `why`: through the hook that waits beside it, or not at all. An answer that was
    /// given first counts, also one that is still on its way, and nothing is closed while somebody may be
    /// giving one in the session.
    pub async fn close(
        &self,
        session: &str,
        transcript: &Path,
        id: &str,
        why: &str,
    ) -> CommandResult {
        if crate::fleet::claude::lock::refuse_reply_if_stopped(&[session]).is_err() {
            return CommandResult::err(STOPPED_FOR_MOVE);
        }
        let Some(rows) = read(transcript).await else {
            return CommandResult::err(NO_HOOK);
        };
        let real = rows.real(id);
        let id = if self.has(id) { id } else { real };
        let message = dialog::closed(why);
        if let Some(d) = rows.done.iter().find(|d| d.id == real) {
            return match d.closed_with(&message) {
                true => took(),
                false => CommandResult::err(ANSWERED_FIRST),
            };
        }
        let closed = |d: &DialogDone| d.closed_with(&message);
        // Closed by an earlier try, or by one beside this: what comes of that is told here too.
        match self.closes_now(id) {
            Some(true) => return outcome(transcript, id, CONFIRM, closed, ANSWERED_FIRST).await,
            Some(false) => return CommandResult::err(ANSWERED_FIRST),
            None => {}
        }
        if is_open(transcript, &rows, real).await == Some(false) {
            return CommandResult::err(MOVED_ON);
        }
        let at = transcript.to_owned();
        let alone = move || super::prompts::nobody_has_open(&at);
        if !tokio::task::spawn_blocking(alone).await.unwrap_or(false) {
            return CommandResult::err(MAY_BE_ANSWERED);
        }
        let give = {
            let mut held = self.held();
            match held.get_mut(id) {
                // One beside this closed it since the look above, and its hook is gone already.
                None if self.handed().get(id).is_some_and(|h| h.closing) => None,
                None => return CommandResult::err(NO_HOOK),
                Some(h) if h.session != session => return CommandResult::err(MOVED_ON),
                Some(h) if h.give.is_none() && h.closing => None,
                Some(h) if h.give.is_none() => return CommandResult::err(ANSWERED_FIRST),
                Some(h) if !h.closes => return CommandResult::err(OLD_HOOK),
                Some(h) => {
                    h.closing = true;
                    h.give.take()
                }
            }
        };
        let Some(give) = give else {
            return outcome(transcript, id, CONFIRM, closed, ANSWERED_FIRST).await;
        };
        let (told, has) = oneshot::channel();
        let say = Say::Close(Closed {
            closed: message.clone(),
        });
        if give.send((say, told)).is_err() || has.await.is_err() {
            return CommandResult::err(NO_HOOK);
        }
        outcome(transcript, id, CONFIRM, closed, ANSWERED_FIRST).await
    }
}

fn took() -> CommandResult {
    CommandResult {
        ok: true,
        ..CommandResult::default()
    }
}

/// Whether the session took what was `given` to its dialog `id`, once its transcript says so.
async fn confirmed(transcript: &Path, id: &str, given: &Given, within: Duration) -> CommandResult {
    // The owner was faster: Claude Code ignores what a hook says after that.
    let took = |d: &DialogDone| d.is(given) || d.was(given);
    outcome(transcript, id, within, took, ANSWERED_FIRST).await
}

/// The same for the dialog's one `text`, that Claude Code's background service was given. When
/// something else answered the dialog, the text may have gone to the session as a message.
pub(super) async fn took_text(transcript: &Path, id: &str, text: &str) -> CommandResult {
    outcome(transcript, id, CONFIRM, |d| d.took(text), ANSWER_UNSURE).await
}

/// What became of the dialog `id`: whether what ended it is `ours`, or else `other`.
async fn outcome(
    transcript: &Path,
    id: &str,
    within: Duration,
    ours: impl Fn(&DialogDone) -> bool,
    other: &str,
) -> CommandResult {
    let until = Instant::now() + within;
    while Instant::now() < until {
        let rows = read(transcript).await;
        let done = rows.and_then(|r| {
            let id = r.real(id).to_owned();
            r.done.into_iter().find(|d| d.id == id)
        });
        if let Some(d) = done {
            return match ours(&d) {
                true => took(),
                false => CommandResult::err(other),
            };
        }
        tokio::time::sleep(LOOK.min(Duration::from_millis(200))).await;
    }
    CommandResult::err(ANSWER_UNSURE)
}

/// `answers`, with each image saved here and pointed at in the text that names it.
fn with_images(
    answers: &[DialogAnswer],
    images: &[PastedImage],
    dir: &Path,
) -> Result<Vec<DialogAnswer>, String> {
    let mut out = answers.to_vec();
    if images.is_empty() {
        return Ok(out);
    }
    let names = |text: &Option<String>, i: &PastedImage| {
        (text.as_deref()).is_some_and(|t| t.contains(&format!("[Image #{}]", i.id)))
    };
    let lost = |i: &PastedImage| !(out.iter()).any(|a| names(&a.words, i) || names(&a.note, i));
    if images.iter().any(lost) {
        return Err("no words or note name one of its images".into());
    }
    for text in out.iter_mut().flat_map(|a| [&mut a.words, &mut a.note]) {
        let its: Vec<PastedImage> = images.iter().filter(|i| names(text, i)).cloned().collect();
        if let (Some(t), false) = (text.as_mut(), its.is_empty()) {
            *t = super::images::attach(dir, t, &its).map_err(|e| format!("{e:#}"))?;
        }
    }
    Ok(out)
}

/// The question dialogs in the transcript at `path`, read off the async threads.
pub(super) async fn read(path: &Path) -> Option<DialogRows> {
    let path = path.to_owned();
    tokio::task::spawn_blocking(move || peek::dialogs(&path))
        .await
        .ok()?
}

/// Which hooks are served: the others are let go at once.
#[derive(Clone, Default)]
pub struct Serves {
    /// Those beside question dialogs and plans (`[dialogs] answers`).
    pub dialogs: bool,
    /// Those beside permission prompts (`[prompts] answers`, [`super::prompts`]), with the way to ask
    /// the fleet server for them.
    pub prompts: Option<super::prompts::Reach>,
}

/// Listen for the hooks until dropped, which lets all of them go. With none to serve, or where it
/// can't listen (said once in the log), every dialog works as it does without pooltime.
pub async fn listen(
    profiles: Arc<ProfileSet>,
    fleet_dir: PathBuf,
    on: Serves,
    changed: Arc<Notify>,
) {
    let path = socket(&fleet_dir);
    // One left by an agent before this one, or from before it was turned off.
    let _ = std::fs::remove_file(&path);
    if !on.dialogs && on.prompts.is_none() {
        return std::future::pending().await;
    }
    let listener = match bind(&fleet_dir, &path) {
        Ok(l) => l,
        Err(e) => {
            tracing::warn!(
                "answers to dialogs by question and to permission prompts are off: {e:#}"
            );
            return std::future::pending().await;
        }
    };
    let dialogs = profiles.dialogs().clone();
    dialogs.listening.store(true, Ordering::Relaxed);
    let _off = Off(&dialogs);
    let mut hooks = tokio::task::JoinSet::new();
    loop {
        while hooks.try_join_next().is_some() {}
        match listener.accept().await {
            Ok((conn, _)) if hooks.len() < MAX_HOOKS && ours(&conn) => {
                let (profiles, changed, on) = (profiles.clone(), changed.clone(), on.clone());
                hooks.spawn(async move { serve(conn, on, &profiles, &changed).await });
            }
            Ok(_) => {}
            Err(e) => {
                tracing::warn!("hook socket: {e}");
                tokio::time::sleep(Duration::from_secs(1)).await;
            }
        }
    }
}

struct Off<'a>(&'a Dialogs);

impl Drop for Off<'_> {
    fn drop(&mut self) {
        self.0.listening.store(false, Ordering::Relaxed);
    }
}

fn bind(fleet_dir: &Path, path: &Path) -> anyhow::Result<UnixListener> {
    use std::os::unix::fs::PermissionsExt;
    crate::fsutil::ensure_private_dir(fleet_dir);
    if !private(fleet_dir) {
        anyhow::bail!("{} is not private to this user", fleet_dir.display());
    }
    let l = UnixListener::bind(path).with_context(|| format!("listen on {}", path.display()))?;
    std::fs::set_permissions(path, std::fs::Permissions::from_mode(0o600))?;
    Ok(l)
}

/// Whether the caller runs as this user.
fn ours(conn: &UnixStream) -> bool {
    conn.peer_cred()
        .is_ok_and(|c| c.uid() == crate::fsutil::uid())
}

/// Tells the hook every [`BEAT`] that this agent is still at it, for as long as it is there. It ends
/// no wait beside it: a hook that prints the answer it was handed and exits has closed its end before
/// the agent reads its word ([`PRINTS`]), and a beat to it fails then.
pub(super) async fn beat(write: &tokio::sync::Mutex<OwnedWriteHalf>) {
    loop {
        tokio::time::sleep(BEAT).await;
        if write.lock().await.write_all(b"\n").await.is_err() {
            return std::future::pending().await;
        }
    }
}

/// One hook, from its first line until it is answered, let go or gone.
async fn serve(conn: UnixStream, on: Serves, profiles: &ProfileSet, changed: &Notify) {
    let (read, mut write) = conn.into_split();
    let mut read = BufReader::new(read.take(MAX_LINE));
    let mut line = String::new();
    let hello = tokio::time::timeout(HELLO, read.read_line(&mut line)).await;
    if !matches!(hello, Ok(Ok(n)) if n > 0) {
        return;
    }
    let Ok(Hello {
        hook,
        says,
        again,
        dialog,
        kept,
        closes,
    }) = serde_json::from_str(&line)
    else {
        return;
    };
    let dirs = profiles.all().iter().map(|p| p.dir.clone()).collect();
    if prompt::call(&hook).is_some() {
        let reach = on.prompts.filter(|_| says && prompt::plain(&line));
        let Some(reach) = reach else {
            if again {
                let _ = say(&mut write, &Word::LetGo).await;
            }
            return;
        };
        let write = tokio::sync::Mutex::new(write);
        let held = async {
            let whose = move || whose(&hook, dirs).map(|asked| (hook, asked));
            let Some((hook, asked)) = super::prompts::in_time(whose).await else {
                return false;
            };
            let prompts = profiles.prompts().clone();
            let ways = (&reach, changed);
            let back = again.then_some(kept);
            super::prompts::serve(&prompts, asked, (&hook, back), &write, &mut read, ways).await
        };
        // In the same task: an agent that hangs is silent. The first beat, "the agent takes this
        // one", goes out before anything else, not only when the look at the files is slow enough:
        // what the agent says must not depend on timing.
        if write.lock().await.write_all(b"\n").await.is_err() {
            return;
        }
        let handed = tokio::select! {
            biased;
            handed = held => handed,
            () = beat(&write) => false,
        };
        // As below: never where this task is dropped.
        if again && !handed {
            let _ = say(&mut *write.lock().await, &Word::LetGo).await;
        }
        return;
    }
    let its = (profiles, dirs, changed);
    let answered = if !on.dialogs {
        false
    } else if crate::fleet::plan::text(&hook).is_some() {
        super::plans::beside((hook, dialog), &mut read, &mut write, its).await
    } else {
        let hook = Hook {
            hook,
            again,
            dialog,
            closes,
        };
        beside(hook, &mut read, &mut write, its).await
    };
    // Never said where this task is dropped, as the agent stops.
    if again && !answered {
        let _ = say(&mut write, &Word::LetGo).await;
    }
}

/// A hook beside a question dialog: its input, and the rest as in its [`Hello`].
struct Hook {
    hook: Value,
    again: bool,
    dialog: Option<String>,
    closes: bool,
}

/// Keeps the hook until its dialog is answered, here or elsewhere, or it is gone. Whether it was
/// handed an answer.
async fn beside(
    Hook {
        hook,
        again,
        dialog,
        closes,
    }: Hook,
    read: &mut BufReader<tokio::io::Take<OwnedReadHalf>>,
    write: &mut OwnedWriteHalf,
    (profiles, dirs, changed): (&ProfileSet, Vec<PathBuf>, &Notify),
) -> bool {
    let of_subagent = of_subagent(&hook);
    let Ok(Some(asks)) = tokio::task::spawn_blocking(move || Asks::of(&hook, dirs)).await else {
        return false;
    };
    let Asks {
        session,
        transcript,
        raw,
    } = asks;
    let its = async {
        match dialog {
            Some(id) => still(&transcript, &raw, &id).await,
            None => Some(find(&transcript, &raw).await),
        }
    };
    let id = tokio::select! {
        id = tokio::time::timeout(FIND, its) => id.ok().flatten(),
        () = gone(read) => None,
    };
    let Some(mut id) = id else { return false };
    if again && say(write, &Word::Beside(id.clone())).await.is_err() {
        return false;
    }
    let shown = peek::questions(&serde_json::json!({"questions": raw}));
    let dialogs = profiles.dialogs().clone();
    let hook = dialogs.hooks.fetch_add(1, Ordering::Relaxed);
    // Once more when its call is written, by that one's id.
    loop {
        let (give, taken) = oneshot::channel();
        let rest = (!of_subagent).then(Rest::default);
        let rests = rest.as_ref().map(Rest::over).unwrap_or_default();
        let held = Held {
            rest,
            hook,
            session: session.clone(),
            raw: raw.clone(),
            shown: shown.clone(),
            by: None,
            // Only one that is told its dialog knows that this is meant.
            closes: closes && again,
            closing: false,
            give: Some(give),
        };
        dialogs.held().insert(id.clone(), held);
        let _held = Release {
            dialogs: &dialogs,
            id: &id,
            hook,
            changed,
        };
        changed.notify_one();
        tracing::debug!(%session, "a hook waits beside a dialog");
        let over = async {
            tokio::select! {
                written = over(&transcript, &id) => written,
                () = rests.notified() => None,
            }
        };
        let written = match wait(&dialogs, (&id, hook), taken, over, read, write).await {
            Wait::Answered => return true,
            Wait::Over => return false,
            Wait::Written(id) => id,
        };
        drop(_held);
        id = written;
    }
}

/// How the wait of a hook ended.
enum Wait {
    /// It was handed an answer.
    Answered,
    Over,
    /// The call of its dialog was written, with this id.
    Written(String),
}

async fn wait(
    dialogs: &Dialogs,
    (id, hook): (&str, u64),
    mut taken: oneshot::Receiver<Taken>,
    over: impl Future<Output = Option<String>>,
    read: &mut BufReader<tokio::io::Take<OwnedReadHalf>>,
    write: &mut OwnedWriteHalf,
) -> Wait {
    tokio::select! {
        biased;
        t = &mut taken => {
            if let Ok((say, told)) = t {
                // Before it has it: from here on another answer would be one too many.
                if let Some(h) = dialogs.held().get(id).filter(|h| h.hook == hook) {
                    let handed = Handed {
                        by: h.by.clone(),
                        closing: h.closing,
                        session: h.session.clone(),
                        raw: h.raw.clone(),
                        shown: h.shown.clone(),
                        at: Instant::now(),
                    };
                    dialogs.handed().insert(id.to_owned(), handed);
                }
                if hand(write, &say).await.is_err() {
                    dialogs.handed().remove(id);
                } else {
                    let _ = told.send(());
                    return Wait::Answered;
                }
            }
        }
        written = over => {
            if let Some(id) = written {
                return Wait::Written(id);
            }
            tracing::debug!("a dialog is over; its hook ends");
        }
        () = gone(read) => {}
    }
    Wait::Over
}

pub(super) async fn say(write: &mut OwnedWriteHalf, word: &Word) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(word)?;
    line.push(b'\n');
    Ok(write.write_all(&line).await?)
}

async fn hand(write: &mut (impl tokio::io::AsyncWrite + Unpin), say: &Say) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(say)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    // It may have read the line and gone by now: what it did with it shows in the transcript.
    let _ = write.shutdown().await;
    Ok(())
}

/// Takes the hook off the list when its connection is done with, however that ends.
struct Release<'a> {
    dialogs: &'a Dialogs,
    id: &'a str,
    hook: u64,
    changed: &'a Notify,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        let mut held = self.dialogs.held();
        if held.get(self.id).is_some_and(|h| h.hook == self.hook) {
            held.remove(self.id);
        }
        drop(held);
        self.changed.notify_one();
    }
}

/// Whether the hook's input is from a subagent.
pub(super) fn of_subagent(hook: &Value) -> bool {
    hook.get("agent_id").is_some_and(|a| !a.is_null())
}

/// Resolves when the hook's end of the connection closes (it says nothing after its first line).
pub(super) async fn gone(read: &mut BufReader<tokio::io::Take<OwnedReadHalf>>) {
    let mut rest = Vec::new();
    let _ = read.read_to_end(&mut rest).await;
}

/// What a hook was started for, where the fleet can do something with it.
#[derive(Debug)]
struct Asks {
    session: String,
    transcript: PathBuf,
    raw: Value,
}

impl Asks {
    /// Blocking. `None` for another tool or event, a session of a profile this agent doesn't serve,
    /// one no job runs (only those are in the fleet), and questions or options that can't be told
    /// apart as a view is shown them.
    fn of(hook: &Value, dirs: Vec<PathBuf>) -> Option<Asks> {
        let text = |k: &str| hook.get(k).and_then(Value::as_str);
        if text("tool_name") != Some(dialog::TOOL) || text("hook_event_name") != Some(dialog::EVENT)
        {
            return None;
        }
        let raw = hook.pointer("/tool_input/questions")?.clone();
        let names = names(&raw)?;
        let Asked {
            session,
            transcript,
            ..
        } = whose(hook, dirs)?;
        let shown = peek::questions(&serde_json::json!({"questions": raw}));
        let apart = names.iter().collect::<std::collections::HashSet<_>>().len() == names.len();
        let apart = apart && dialog::distinct(&shown) && dialog::options_apart(&raw, &shown);
        apart.then_some(Asks {
            session,
            transcript,
            raw,
        })
    }
}

/// Which session of the fleet a hook's input is from: `None` for one of a profile this agent doesn't
/// serve, and for one no job runs. Blocking.
pub(super) fn whose(hook: &Value, dirs: Vec<PathBuf>) -> Option<Asked> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    let transcript = Path::new(text("transcript_path")?).canonicalize().ok()?;
    let (dir, projects) = dirs.into_iter().find_map(|d| {
        let projects = d.join("projects").canonicalize().ok()?;
        transcript.starts_with(&projects).then_some((d, projects))
    })?;
    Some(Asked {
        session: peek::canonical_session(&dir, text("session_id")?)?,
        dir,
        projects,
        transcript,
    })
}

/// The questions' own texts.
pub fn names(raw: &Value) -> Option<Vec<&str>> {
    let all = raw.as_array()?.iter();
    all.map(|q| q.get("question")?.as_str()).collect()
}

/// Wait for the transcript to show exactly one open dialog with these questions: its id. The hook
/// isn't told it, and an answered one with the same words may be just before it. Where the call isn't
/// written, the job's file has the dialog, which gives it an id of our own.
async fn find(transcript: &Path, raw: &Value) -> String {
    let mut watch = Changes::default();
    let since = Instant::now();
    let (mut rows, mut state) = (None, None);
    loop {
        if watch.changed(transcript) {
            rows = read(transcript).await;
            if let Some(id) = rows.as_ref().and_then(|rows| only_open(rows, raw)) {
                return id;
            }
        }
        if let Some(rows) = rows.clone().filter(|_| since.elapsed() >= unwritten::AFTER) {
            let (path, raw, known) = (transcript.to_owned(), raw.clone(), state.take());
            let its = move || {
                let state = known.or_else(|| unwritten::state_file(&path))?;
                let id = not_written(&state, &rows, &raw);
                Some((state, id))
            };
            let its = tokio::task::spawn_blocking(its).await.ok().flatten();
            let (file, id) = its.unzip();
            if let Some(id) = id.flatten() {
                return id;
            }
            state = file;
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// The id of the dialog that asks `raw`, where the session waits at it by its file at `state`, and its
/// transcript, with these `rows`, doesn't have it. For a hook that has waited for
/// [`unwritten::AFTER`]. Blocking.
pub fn not_written(state: &Path, rows: &DialogRows, raw: &Value) -> Option<String> {
    let u = unwritten::open(&unwritten::read(state)?, rows)?;
    same(&u.raw, raw).then_some(u.id)
}

/// What the open dialog `id` asks, by the transcript with these `rows`, or by the job's file.
pub(super) async fn raw_of(transcript: &Path, rows: DialogRows, id: &str) -> Option<Value> {
    let real = rows.real(id);
    if let Some((_, raw)) = rows.open.iter().find(|(open, _)| open == real) {
        return Some(raw.clone());
    }
    let (path, id) = (transcript.to_owned(), id.to_owned());
    let by_state = move || {
        let state = unwritten::read(&unwritten::state_file(&path)?)?;
        unwritten::open(&state, &rows).filter(|u| u.id == id)
    };
    let u = tokio::task::spawn_blocking(by_state).await.ok().flatten();
    u.map(|u| u.raw)
}

/// Whether the dialog `id` is open: by the transcript, with these `rows`, or for one that is not in it
/// by the job's file, which may not tell ([`unwritten::is_open`]).
pub(super) async fn is_open(transcript: &Path, rows: &DialogRows, id: &str) -> Option<bool> {
    if !unwritten::is_stand_in(id) {
        return Some(rows.open.iter().any(|(open, _)| open == id));
    }
    let (path, id, rows) = (transcript.to_owned(), id.to_owned(), rows.clone());
    let by_state = move || unwritten::is_open(&unwritten::state_file(&path)?, &rows, &id);
    tokio::task::spawn_blocking(by_state).await.ok().flatten()
}

/// The one open dialog of `rows` that asks `raw`.
pub fn only_open(rows: &DialogRows, raw: &Value) -> Option<String> {
    let mut open = rows.open.iter().filter(|(_, q)| same(q, raw));
    match (open.next(), open.next()) {
        (Some((id, _)), None) => Some(id.clone()),
        _ => None,
    }
}

/// Whether two calls ask the same questions.
pub fn same(a: &Value, b: &Value) -> bool {
    names(a).is_some() && names(a) == names(b)
}

/// Whether the dialog `id`, which asks `raw`, is still open, for a hook that was beside it before:
/// another one in the same words may be by now, which is not its own. The id it has now, which is
/// another one when its call was written meanwhile.
async fn still(transcript: &Path, raw: &Value, id: &str) -> Option<String> {
    let since = Instant::now();
    loop {
        if let Some(rows) = read(transcript).await {
            let id = rows.real(id);
            let open = match unwritten::is_stand_in(id) {
                true => is_open(transcript, &rows, id).await != Some(false),
                false => (rows.open.iter()).any(|(open, q)| open == id && same(q, raw)),
            };
            // The session may be between two things it waits for.
            if open || !unwritten::is_stand_in(id) || since.elapsed() >= GONE {
                return open.then(|| id.to_owned());
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Resolves when the dialog `id` is open no more, or, with the id of its call, once that is written.
async fn over(transcript: &Path, id: &str) -> Option<String> {
    let (mut watch, mut state_watch) = (Changes::default(), Changes::default());
    let (mut state, mut gone) = (None, None::<Instant>);
    loop {
        // It is found by what is in it, so not while it is being written: that says nothing either.
        if state.is_none() && unwritten::is_stand_in(id) {
            let path = transcript.to_owned();
            let file = tokio::task::spawn_blocking(move || unwritten::state_file(&path));
            state = file.await.ok().flatten();
        }
        // One that couldn't be read is being written, and changes once more.
        let in_state = (state.as_ref()).is_some_and(|state| state_watch.changed(state));
        if watch.changed(transcript) || in_state || gone.is_some() {
            // One that can't be read now says nothing.
            if let Some(rows) = read(transcript).await {
                let real = rows.real(id);
                let written = rows.open.iter().any(|(open, _)| open == real);
                match &state {
                    _ if written && real != id => return Some(real.to_owned()),
                    _ if written => {}
                    Some(state) if real == id => {
                        let (state, id) = (state.clone(), id.to_owned());
                        let look = move || unwritten::is_open(&state, &rows, &id);
                        let open = tokio::task::spawn_blocking(look).await.ok().flatten();
                        gone = match open {
                            Some(false) => Some(gone.unwrap_or_else(Instant::now)),
                            _ => None,
                        };
                        if gone.is_some_and(|since| since.elapsed() >= GONE) {
                            return None;
                        }
                    }
                    None if real == id && unwritten::is_stand_in(id) => {}
                    _ => return None,
                }
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Whether a file changed since it was last asked about.
#[derive(Default)]
pub struct Changes(Option<(u64, Option<SystemTime>)>);

impl Changes {
    pub fn changed(&mut self, path: &Path) -> bool {
        let now = std::fs::metadata(path)
            .ok()
            .map(|m| (m.len(), m.modified().ok()));
        let changed = now != self.0 || self.0.is_none();
        self.0 = now;
        changed
    }
}

#[cfg(test)]
pub(super) mod tests {
    use super::*;
    use crate::fleet::agent::profiles::fake::FakeProfiles;
    use serde_json::json;
    use std::io::Write;

    fn questions() -> Value {
        json!([
            {"question": "Which color?", "header": "Color", "multiSelect": false,
             "options": [{"label": "Red", "description": "warm"}, {"label": "Blue"}]},
            {"question": "Which fruits?", "header": "Fruits", "multiSelect": true,
             "options": [{"label": "Apple"}, {"label": "Plum"}]},
        ])
    }

    fn color(label: &str) -> Vec<DialogAnswer> {
        vec![DialogAnswer {
            question: "Which color?".into(),
            picked: vec![label.into()],
            ..DialogAnswer::default()
        }]
    }

    /// An agent's listener over a made-up profile with one session, whose transcript grows.
    pub(in crate::fleet::agent) struct Rig {
        /// The session's id: its own, as sessions are locked by it for the whole process.
        pub sid: String,
        pub f: FakeProfiles,
        fleet: PathBuf,
        pub profiles: Arc<ProfileSet>,
        pub transcript: PathBuf,
        images: PathBuf,
        listener: tokio::task::JoinHandle<()>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.listener.abort();
        }
    }

    impl Rig {
        pub async fn new(on: bool) -> Rig {
            let f = FakeProfiles::new(&["a", "b"]);
            // Not the default profile.
            let dir = f.dir(1);
            let job = dir.join("jobs/job1");
            std::fs::create_dir_all(&job).unwrap();
            let sid = format!("aaaaaaaa-0000-4000-8000-{}", crate::util::random_hex(6));
            let state = json!({"sessionId": sid, "state": "blocked"});
            std::fs::write(job.join("state.json"), state.to_string()).unwrap();
            let project = dir.join("projects/-w-shop");
            std::fs::create_dir_all(&project).unwrap();
            let transcript = project.join(format!("{sid}.jsonl"));
            std::fs::write(&transcript, "").unwrap();
            let profiles = Arc::new(f.set());
            let fleet = f.root().join("private/fleet");
            let listener = tokio::spawn(listen(
                profiles.clone(),
                fleet.clone(),
                Serves {
                    dialogs: on,
                    ..Serves::default()
                },
                Arc::new(Notify::new()),
            ));
            let rig = Rig {
                sid,
                images: f.root().join("img"),
                f,
                fleet,
                profiles,
                transcript,
                listener,
            };
            if on {
                until(|| rig.profiles.dialogs().listening()).await;
            }
            rig
        }

        pub fn row(&self, v: Value) {
            let mut f = std::fs::File::options()
                .append(true)
                .open(&self.transcript)
                .unwrap();
            writeln!(f, "{v}").unwrap();
        }

        fn opens(&self, id: &str) {
            self.asks(id, questions());
        }

        pub fn asks(&self, id: &str, questions: Value) {
            self.row(json!({"type": "assistant", "message": {"content": [
                {"type": "tool_use", "id": id, "name": "AskUserQuestion",
                 "input": {"questions": questions}}]}}));
        }

        pub fn answered(&self, id: &str, answers: Value) {
            self.row(
                json!({"type": "user", "toolUseResult": {"questions": questions(), "answers": answers},
                "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "x"}]}}),
            );
        }

        pub fn input(&self) -> Value {
            json!({"session_id": self.sid, "transcript_path": self.transcript,
                   "hook_event_name": "PermissionRequest", "tool_name": "AskUserQuestion",
                   "tool_input": {"questions": questions()}})
        }

        pub async fn hook(&self, input: &Value) -> UnixStream {
            let mut c = UnixStream::connect(socket(&self.fleet)).await.unwrap();
            let line = serde_json::to_string(&json!({"hook": input})).unwrap();
            c.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            c
        }

        /// A hook that comes back when the agent stops, beside `dialog` if it says so.
        pub async fn again(&self, input: &Value, dialog: Option<&str>) -> UnixStream {
            let hello = Hello {
                hook: input.clone(),
                says: false,
                again: true,
                dialog: dialog.map(str::to_owned),
                kept: None,
                closes: true,
            };
            let mut c = UnixStream::connect(socket(&self.fleet)).await.unwrap();
            let line = serde_json::to_string(&hello).unwrap();
            c.write_all(format!("{line}\n").as_bytes()).await.unwrap();
            c
        }

        /// A hook that waits beside `id`.
        async fn waiting(&self, id: &str) -> UnixStream {
            let c = self.hook(&self.input()).await;
            until(|| self.marked().as_deref() == Some(id)).await;
            c
        }

        /// The session is listed, and its process says `status`.
        pub fn look(&self, status: Option<SessionStatus>) {
            let s = SessionInfo {
                session_id: self.sid.clone(),
                status,
                ..SessionInfo::default()
            };
            self.profiles.dialogs().look(&[s], &[], "a");
        }

        /// The session as it is reported.
        pub fn reported(&self) -> SessionInfo {
            let mut all = [SessionInfo {
                session_id: self.sid.clone(),
                ..SessionInfo::default()
            }];
            self.profiles.dialogs().mark(&mut all);
            let [s] = all;
            s
        }

        /// The dialog the session is reported with.
        pub fn marked(&self) -> Option<String> {
            self.reported().dialog_hook
        }

        async fn answer(&self, id: &str, answers: &[DialogAnswer]) -> CommandResult {
            let d = self.profiles.dialogs();
            d.answer(
                &self.sid,
                &self.transcript,
                id,
                answers,
                &[],
                (&self.images, None),
            )
            .await
        }
    }

    pub(in crate::fleet::agent) async fn until(f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(10);
        while !f() {
            assert!(Instant::now() < end, "never came");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    /// All the agent said before it closed the connection.
    pub(in crate::fleet::agent) async fn heard(mut c: UnixStream) -> String {
        let mut out = String::new();
        let read = c.read_to_string(&mut out);
        let _ = tokio::time::timeout(Duration::from_secs(10), read)
            .await
            .expect("let go");
        out
    }

    #[tokio::test]
    async fn the_waiting_hook_gets_the_answers_to_its_dialog() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        let answers = [
            color("Red").remove(0),
            DialogAnswer {
                question: "Which fruits?".into(),
                picked: vec!["Plum".into()],
                words: Some("mango, ripe".into()),
                note: Some("two of each".into()),
            },
        ];
        let session = async {
            let got = heard(c).await;
            let got: Value = serde_json::from_str(&got).unwrap();
            assert_eq!(
                got,
                json!({"answers": {"Which color?": "Red", "Which fruits?": "Plum, \"mango, ripe\""},
                       "notes": {"Which fruits?": "two of each"}})
            );
            rig.answered("t1", got["answers"].clone());
        };
        let (r, ()) = tokio::join!(rig.answer("t1", &answers), session);
        assert!(r.ok, "{r:?}");
        until(|| rig.marked().is_none()).await;
        // A second answer comes too late, and says so.
        let r = rig.answer("t1", &color("Blue")).await;
        assert_eq!(r.error.as_deref(), Some(ANSWERED_FIRST));
    }

    const WHY: &str = "the page was dropped";

    /// Claude Code's file of a process that runs: this one.
    fn own_file() -> String {
        format!("{}.json", std::process::id())
    }

    impl Rig {
        /// Claude Code's process says whether somebody has the session open.
        fn open_for_somebody(&self, is: bool) {
            let dir = self.f.dir(1).join("sessions");
            std::fs::create_dir_all(&dir).unwrap();
            let mut v = json!({"sessionId": self.sid, "status": "waiting"});
            if !is {
                v["unwatched"] = json!(true);
            }
            std::fs::write(dir.join(own_file()), v.to_string()).unwrap();
        }

        async fn close(&self, id: &str) -> CommandResult {
            let d = self.profiles.dialogs();
            d.close(&self.sid, &self.transcript, id, WHY).await
        }

        /// As Claude Code writes that a hook turned the call down.
        fn denied(&self, id: &str, message: &str) {
            self.row(
                json!({"type": "user", "toolUseResult": format!("Error: {message}"),
                "message": {"content": [{"type": "tool_result", "tool_use_id": id,
                    "is_error": true, "content": message}]}}),
            );
        }

        /// A hook that can close its dialog `id` waits there.
        async fn closable(&self, id: &str) -> UnixStream {
            self.opens(id);
            let c = self.again(&self.input(), None).await;
            until(|| self.marked().as_deref() == Some(id)).await;
            c
        }
    }

    #[tokio::test]
    async fn a_dialog_is_closed_with_words_that_are_nobodys_answer() {
        let rig = Rig::new(true).await;
        rig.open_for_somebody(false);
        let c = rig.closable("t1").await;
        let session = async {
            let got = heard(c).await;
            let (beside, close) = got.trim_end().split_once('\n').unwrap();
            assert_eq!(beside, r#"{"beside":"t1"}"#);
            let said: Closed = serde_json::from_str(close).unwrap();
            assert!(said.closed.starts_with("Nobody answered this question."));
            assert!(said.closed.contains(&format!("“{WHY}”")));
            // An older hook, or one beside a plan, could take it for no answer.
            assert!(serde_json::from_str::<Given>(close).is_err());
            rig.denied("t1", &said.closed);
        };
        let (r, ()) = tokio::join!(rig.close("t1"), session);
        assert!(r.ok, "{r:?}");
        // Asked again because nobody heard: it is that one. The owner's answer comes too late.
        assert!(rig.close("t1").await.ok);
        let late = rig.answer("t1", &color("Red")).await;
        assert_eq!(late.error.as_deref(), Some(ANSWERED_FIRST));
        // Nothing of it is taken for words of the owner's.
        let peek = peek::parse(&std::fs::read_to_string(&rig.transcript).unwrap(), 1);
        assert_eq!((peek.owner_said, peek.answered_at), (None, None));
    }

    #[tokio::test]
    async fn a_dialog_that_is_the_owners_is_not_closed() {
        let rig = Rig::new(true).await;
        rig.open_for_somebody(true);
        let c = rig.closable("t1").await;
        let refused = |r: CommandResult, why: &str| {
            assert_eq!((r.ok, r.error.as_deref()), (false, Some(why)));
        };
        refused(rig.close("t1").await, MAY_BE_ANSWERED);
        // Nothing says whether.
        std::fs::remove_file(rig.f.dir(1).join("sessions").join(own_file())).unwrap();
        refused(rig.close("t1").await, MAY_BE_ANSWERED);
        rig.open_for_somebody(false);
        refused(rig.close("t0").await, MOVED_ON);
        // Another session's.
        let d = rig.profiles.dialogs();
        let other = d.close("s-other", &rig.transcript, "t1", WHY).await;
        refused(other, MOVED_ON);
        assert_eq!(rig.marked().as_deref(), Some("t1"), "it still waits");

        // Their answer is on its way.
        let session = async {
            heard(c).await;
            refused(rig.close("t1").await, ANSWERED_FIRST);
            rig.answered("t1", json!({"Which color?": "Red"}));
        };
        let red = color("Red");
        let (r, ()) = tokio::join!(rig.answer("t1", &red), session);
        assert!(r.ok, "{r:?}");
        refused(rig.close("t1").await, ANSWERED_FIRST);
    }

    /// A second call while the first is on its way is no sign of an answer: both hear what came of it.
    #[tokio::test]
    async fn a_dialog_closed_twice_at_once_is_closed_for_both() {
        let rig = Rig::new(true).await;
        rig.open_for_somebody(false);
        let c = rig.closable("t1").await;
        let session = async {
            let got = heard(c).await;
            let said: Closed = serde_json::from_str(got.lines().last().unwrap()).unwrap();
            // The hook is gone, and the session has shown nothing of it yet.
            until(|| rig.marked().is_none()).await;
            let shows = async {
                tokio::time::sleep(LOOK * 5).await;
                rig.denied("t1", &said.closed);
            };
            tokio::join!(rig.close("t1"), shows).0
        };
        let (first, beside, later) = tokio::join!(rig.close("t1"), rig.close("t1"), session);
        assert!(
            first.ok && beside.ok && later.ok,
            "{first:?} {beside:?} {later:?}"
        );
    }

    /// A hook of a pooltime from before this would end at the word, with the dialog still open.
    #[tokio::test]
    async fn a_hook_that_cant_close_its_dialog_is_left_beside_it() {
        let rig = Rig::new(true).await;
        rig.open_for_somebody(false);
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        let r = rig.close("t1").await;
        assert_eq!(r.error.as_deref(), Some(OLD_HOOK));
        let red = color("Red");
        let session = async {
            assert!(heard(c).await.contains("Red"));
            rig.answered("t1", json!({"Which color?": "Red"}));
        };
        let (r, ()) = tokio::join!(rig.answer("t1", &red), session);
        assert!(r.ok, "{r:?}");
    }

    /// Nobody heard that it got in: sent again, it is no failure, and goes to no other dialog.
    #[tokio::test]
    async fn the_same_answer_again_is_not_too_late() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        let red = color("Red");
        let session = async {
            heard(c).await;
            // The hook is gone, and the session has shown nothing of it yet.
            until(|| rig.marked().is_none()).await;
            let again = rig.answer("t1", &red);
            let shows = async {
                tokio::time::sleep(LOOK * 5).await;
                rig.answered("t1", json!({"Which color?": "Red"}));
            };
            let (again, ()) = tokio::join!(again, shows);
            again
        };
        let (first, again) = tokio::join!(rig.answer("t1", &red), session);
        assert!(first.ok && again.ok, "{first:?} {again:?}");
        let late = rig.answer("t1", &red).await;
        assert!(late.ok, "{late:?}");
        let other = rig.answer("t1", &color("Blue")).await;
        assert_eq!(other.error.as_deref(), Some(ANSWERED_FIRST));
    }

    #[tokio::test]
    async fn a_session_with_hooks_beside_two_dialogs_says_so() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let _first = rig.waiting("t1").await;
        let mut other = questions();
        other[0]["question"] = json!("Which size?");
        rig.asks("t2", other.clone());
        let mut input = rig.input();
        input["tool_input"]["questions"] = other;
        let second = rig.hook(&input).await;
        until(|| rig.profiles.dialogs().held().len() == 2).await;
        let s = rig.reported();
        assert!(s.dialogs && s.dialog_hook.is_some(), "one can be answered");
        drop(second);
        until(|| !rig.reported().dialogs).await;
        assert_eq!(rig.marked().as_deref(), Some("t1"));
    }

    #[tokio::test]
    async fn only_the_open_dialog_is_answered() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let first = rig.waiting("t1").await;
        // Answered by hand, and the same questions right after it.
        rig.answered("t1", json!({"Which color?": "Blue"}));
        assert_eq!(heard(first).await, "", "let go, with nothing to print");
        rig.opens("t2");
        let _second = rig.waiting("t2").await;
        for (id, why) in [("t1", ANSWERED_FIRST), ("t0", MOVED_ON)] {
            let r = rig.answer(id, &color("Red")).await;
            assert_eq!((r.ok, r.error.as_deref()), (false, Some(why)), "{id}");
        }
        // One that doesn't fit leaves the hook waiting.
        let r = rig.answer("t2", &color("Green")).await;
        assert!(r.error.unwrap().starts_with(BAD_ANSWER));
        assert_eq!(rig.marked().as_deref(), Some("t2"));
    }

    /// The owner picked in the session while the answer was on its way: Claude Code took theirs.
    #[tokio::test]
    async fn an_answer_by_hand_wins_and_the_sender_is_told() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        let session = async {
            heard(c).await;
            rig.answered("t1", json!({"Which color?": "Blue"}));
        };
        let red = color("Red");
        let (r, ()) = tokio::join!(rig.answer("t1", &red), session);
        assert_eq!(r.error.as_deref(), Some(ANSWERED_FIRST));
        // Nothing came of it at all: that can't be told.
        rig.opens("t2");
        let r = confirmed(&rig.transcript, "t2", &Given::default(), LOOK * 5).await;
        assert_eq!(r.error.as_deref(), Some(ANSWER_UNSURE));
    }

    /// As a session wrote it that kept its hook for hours: a question beside other calls of one message,
    /// answered in the session with words of the owner's own, and then Claude Code's copy of what goes to
    /// the model, which has the call again and no answer after it.
    #[tokio::test]
    async fn a_copy_of_the_call_after_its_answer_does_not_open_the_dialog_again() {
        let rig = Rig::new(true).await;
        let bash = |id: &str| json!({"type": "tool_use", "id": id, "name": "Bash", "input": {}});
        let asks = json!({"type": "tool_use", "id": "t1", "name": "AskUserQuestion",
                          "input": {"questions": questions()}});
        let (b1, b2) = (bash("b1"), bash("b2"));
        // Each call of the message has a row of its own, and each result goes on from its call's.
        let call = |uuid: &str, parent: Option<&str>, c: &Value| {
            rig.row(
                json!({"type": "assistant", "uuid": uuid, "parentUuid": parent,
                           "message": {"id": "m1", "content": [c]}}),
            );
        };
        let result = |uuid: &str, parent: &str, id: &str, answers: Value| {
            rig.row(json!({"type": "user", "uuid": uuid, "parentUuid": parent,
                "toolUseResult": {"answers": answers},
                "message": {"content": [{"type": "tool_result", "tool_use_id": id, "content": "x"}]}}));
        };
        call("a1", None, &b1);
        call("a2", Some("a1"), &b2);
        call("a3", Some("a2"), &asks);
        result("r1", "a1", "b1", Value::Null);
        result("r2", "a2", "b2", Value::Null);
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().as_deref() == Some("t1")).await;
        let own = json!({"Which color?": "the one of the old shop", "Which fruits?": "none"});
        result("r3", "a3", "t1", own);
        rig.row(json!({"type": "attachment", "uuid": "x1", "parentUuid": "r3"}));
        rig.row(
            json!({"type": "api-request-blob", "message": {"role": "assistant",
            "content": [{"type": "thinking", "thinking": ""}, b1, b2, asks]}}),
        );
        let all = heard(c).await;
        assert!(all.ends_with("\"let_go\"\n"), "{all}");
        until(|| rig.marked().is_none()).await;
        // Nor for a hook that comes to the next agent with its dialog.
        let all = heard(rig.again(&rig.input(), Some("t1")).await).await;
        assert_eq!(all, "\"let_go\"\n");
        assert_eq!(rig.marked(), None);
    }

    /// Whatever the transcript seems to say: a session that does nothing waits at no dialog.
    #[tokio::test]
    async fn a_session_that_does_nothing_has_no_dialog_open() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let look = |status| rig.look(status);
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().as_deref() == Some("t1")).await;
        // At the dialog, in a turn, or nothing known of it.
        for status in [
            Some(SessionStatus::Waiting),
            Some(SessionStatus::Busy),
            None,
        ] {
            look(status);
            tokio::time::sleep(GONE + LOOK).await;
            look(status);
            assert_eq!(rig.marked().as_deref(), Some("t1"), "{status:?}");
        }
        // One look may be from before the dialog came up, and one between two is no end.
        for status in [SessionStatus::Idle, SessionStatus::Waiting] {
            look(Some(status));
            tokio::time::sleep(GONE + LOOK).await;
        }
        look(Some(SessionStatus::Idle));
        assert_eq!(rig.marked().as_deref(), Some("t1"));
        // However long ago it was, when no listing came since.
        tokio::time::sleep(GONE + LOOK).await;
        assert_eq!(rig.marked().as_deref(), Some("t1"));
        // Nor an old listing, or what another session says that went on from this one.
        let s = |sid: &str, status| SessionInfo {
            session_id: sid.into(),
            other_ids: vec![rig.sid.clone()],
            profile: Some("b".into()),
            status: Some(status),
            ..SessionInfo::default()
        };
        look(Some(SessionStatus::Waiting));
        let d = rig.profiles.dialogs();
        let old = [s(&rig.sid, SessionStatus::Idle)];
        let other = [
            s("another", SessionStatus::Idle),
            s(&rig.sid, SessionStatus::Waiting),
        ];
        for _ in 0..2 {
            d.look(&old, &["b".into()], "a");
            tokio::time::sleep(GONE + LOOK).await;
        }
        assert!(d.any(&rig.sid));
        assert_eq!(rig.marked().as_deref(), Some("t1"));
        for _ in 0..2 {
            d.look(&other, &[], "a");
            tokio::time::sleep(GONE + LOOK).await;
        }
        assert!(d.any(&rig.sid));
        let mut both = other;
        d.mark(&mut both);
        assert_eq!(both[0].dialog_hook, None);
        assert_eq!(both[1].dialog_hook.as_deref(), Some("t1"));
        look(Some(SessionStatus::Idle));
        tokio::time::sleep(GONE + LOOK).await;
        look(Some(SessionStatus::Idle));
        let all = heard(c).await;
        assert!(all.ends_with("\"let_go\"\n"), "{all}");
        until(|| !rig.profiles.dialogs().any(&rig.sid)).await;
    }

    /// Its session may do nothing while a subagent goes on, so that says nothing of a subagent's dialog.
    #[tokio::test]
    async fn a_subagents_dialog_stays_while_its_session_does_nothing() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let mut input = rig.input();
        input["agent_id"] = json!("a1");
        let _c = rig.again(&input, None).await;
        until(|| rig.marked().as_deref() == Some("t1")).await;
        rig.look(Some(SessionStatus::Idle));
        tokio::time::sleep(GONE + LOOK).await;
        rig.look(Some(SessionStatus::Idle));
        tokio::time::sleep(LOOK * 3).await;
        assert_eq!(rig.marked().as_deref(), Some("t1"));
    }

    /// The copy of what goes to the model, which can come before the row of the answer, says that the
    /// dialog is over, and not with what. It never makes an answer one that arrived.
    #[tokio::test]
    async fn the_copy_sent_to_the_model_confirms_no_answer() {
        let rig = Rig::new(true).await;
        let copy = |ids: &[&str]| {
            let of = |id: &&str| json!({"type": "tool_result", "tool_use_id": id, "content": "x"});
            let all: Vec<Value> = ids.iter().map(of).collect();
            rig.row(
                json!({"type": "api-request-blob", "message": {"role": "user", "content": all}}),
            );
        };
        let given = |picked: &str| Given {
            answers: [("Which color?".to_owned(), json!(picked))]
                .into_iter()
                .collect(),
            ..Given::default()
        };
        let hook = |id: &'static str, picked: &str, within| {
            let (at, given) = (rig.transcript.clone(), given(picked));
            async move { confirmed(&at, id, &given, within).await.error }
        };
        let text = |id: &'static str, picked: &'static str, within| {
            let at = rig.transcript.clone();
            async move {
                let ours = |d: &DialogDone| d.took(picked);
                (outcome(&at, id, within, ours, ANSWER_UNSURE).await).error
            }
        };
        let unsure = Some(ANSWER_UNSURE.to_owned());
        // An earlier one was answered with the same words: that says nothing of this one.
        rig.opens("t1");
        rig.answered("t1", json!({"Which color?": "Red"}));
        rig.opens("t2");
        copy(&["t1", "t2"]);
        assert_eq!(hook("t2", "Red", LOOK * 5).await, unsure);
        assert_eq!(text("t2", "Red", LOOK * 5).await, unsure);
        // It was answered by hand with something else.
        rig.answered("t2", json!({"Which color?": "Blue"}));
        let first = Some(ANSWERED_FIRST.to_owned());
        assert_eq!(hook("t2", "Red", CONFIRM).await, first);
        assert_eq!(text("t2", "Red", CONFIRM).await, unsure);
        // What it was answered with is found behind the copy.
        assert_eq!(hook("t2", "Blue", CONFIRM).await, None);
        assert_eq!(text("t2", "Blue", CONFIRM).await, None);
    }

    #[tokio::test]
    async fn without_a_waiting_hook_it_says_so() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let r = rig.answer("t1", &color("Red")).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        // One that is gone again (the turn was stopped, say).
        drop(rig.waiting("t1").await);
        until(|| rig.marked().is_none()).await;
        let r = rig.answer("t1", &color("Red")).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
        // The owner wrote after a dialog that was cut off.
        let c = rig.waiting("t1").await;
        rig.row(json!({"type": "user", "origin": {"kind": "human"},
            "message": {"content": [{"type": "text", "text": "Go on."}]}}));
        assert_eq!(heard(c).await, "");
    }

    #[tokio::test]
    async fn a_hook_that_is_not_the_fleets_is_let_go_at_once() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let elsewhere = rig.fleet.join("t.jsonl");
        std::fs::copy(&rig.transcript, &elsewhere).unwrap();
        let mut twice = questions();
        twice[1]["question"] = twice[0]["question"].clone();
        // Tokens a view doesn't show: it has the same option twice.
        let mut alike = questions();
        alike[0]["options"] =
            json!([{"label": "Use xoxb-FAKE-0000-abc"}, {"label": "Use xoxb-FAKE-0000-xyz"}]);
        rig.asks("t2", alike.clone());
        for (at, v) in [
            ("/session_id", json!("bbbbbbbb-0000-4000-8000-000000000002")),
            ("/transcript_path", json!(elsewhere)),
            ("/tool_name", json!("Bash")),
            ("/hook_event_name", json!("PreToolUse")),
            ("/tool_input", json!({})),
            ("/tool_input/questions", twice),
            ("/tool_input/questions", alike),
        ] {
            let mut input = rig.input();
            *input.pointer_mut(at).unwrap() = v;
            assert_eq!(heard(rig.hook(&input).await).await, "", "{at}");
        }
        assert_eq!(rig.marked(), None);
    }

    impl Rig {
        pub fn state_file(&self) -> PathBuf {
            self.f.dir(1).join("jobs/job1/state.json")
        }

        /// The session waits at a dialog with these questions, which its transcript doesn't have.
        pub fn waits_unwritten(&self, questions: &Value) {
            let state = unwritten::tests::state_at(&self.sid, questions, "2026-12-28T10:00:00Z");
            std::fs::write(self.state_file(), state.to_string()).unwrap();
        }

        /// It goes on.
        fn goes_on(&self) {
            let state = json!({"sessionId": self.sid, "state": "working", "tempo": "active"});
            std::fs::write(self.state_file(), state.to_string()).unwrap();
        }
    }

    /// #560: the hook was let go, and nothing could answer the dialog.
    #[tokio::test]
    async fn a_dialog_that_is_not_written_is_answered_through_its_hook() {
        let rig = Rig::new(true).await;
        rig.waits_unwritten(&questions());
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        let id = rig.marked().unwrap();
        assert!(unwritten::is_stand_in(&id));
        // The hook knows what the job's file leaves out.
        let state = unwritten::read(&rig.state_file()).unwrap();
        let u = unwritten::of_session(&state, &rig.transcript).unwrap();
        let mut q = Some(u.question());
        assert_eq!(q.as_ref().unwrap().questions[1].header, None);
        rig.profiles.dialogs().fill(&mut q);
        let q = q.unwrap();
        assert_eq!(q.tool_use_id, id);
        assert_eq!(q.questions[1].header.as_deref(), Some("Fruits"));
        assert!(q.questions[1].multi_select);

        let red = color("Red");
        let session = async {
            let said = heard(c).await;
            let (first, given) = said.trim_end().split_once('\n').unwrap();
            assert_eq!(words(first), [Word::Beside(id.clone())]);
            let given: Value = serde_json::from_str(given).unwrap();
            assert_eq!(given["answers"], json!({"Which color?": "Red"}));
            // Now it is written, with its answer.
            rig.goes_on();
            rig.opens("t1");
            rig.answered("t1", given["answers"].clone());
        };
        let (r, ()) = tokio::join!(rig.answer(&id, &red), session);
        assert!(r.ok, "{r:?}");
        let again = rig.answer(&id, &red).await;
        assert!(again.ok, "the same, sent again: {again:?}");
        let r = rig.answer(&id, &color("Blue")).await;
        assert_eq!(r.error.as_deref(), Some(ANSWERED_FIRST));
    }

    #[tokio::test]
    async fn a_hook_beside_a_dialog_that_is_not_written_ends_with_it() {
        let rig = Rig::new(true).await;
        rig.waits_unwritten(&questions());
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        let id = rig.marked().unwrap();
        // A file that is being written says nothing.
        std::fs::write(rig.state_file(), "{").unwrap();
        tokio::time::sleep(LOOK * 10).await;
        assert_eq!(rig.marked().as_ref(), Some(&id));
        // A subagent's permission prompt in front of it doesn't end it, and an answer gets there.
        let state = json!({"sessionId": rig.sid, "tempo": "blocked", "needs": "approve Bash"});
        std::fs::write(rig.state_file(), state.to_string()).unwrap();
        tokio::time::sleep(GONE * 3).await;
        assert_eq!(rig.marked().as_ref(), Some(&id));
        let r = rig.answer(&id, &color("Green")).await;
        assert!(r.error.unwrap().starts_with(BAD_ANSWER));
        // Nor does another dialog.
        rig.waits_unwritten(&json!([{"question": "Which size?"}]));
        tokio::time::sleep(GONE * 3).await;
        assert_eq!(rig.marked().as_ref(), Some(&id));
        rig.goes_on();
        assert_eq!(
            words(&heard(c).await),
            [Word::Beside(id.clone()), Word::LetGo]
        );
        let r = rig.answer(&id, &color("Red")).await;
        assert_eq!(r.error.as_deref(), Some(MOVED_ON));
        // Without a hook it says so, as for any dialog.
        rig.waits_unwritten(&questions());
        let r = rig.answer(&id, &color("Red")).await;
        assert_eq!(r.error.as_deref(), Some(NO_HOOK));
    }

    /// #588: the hook was let go where the file was being written as its wait began.
    #[tokio::test]
    async fn a_job_file_that_is_being_written_as_the_wait_begins_says_nothing() {
        let rig = Rig::new(true).await;
        rig.waits_unwritten(&questions());
        let rows = read(&rig.transcript).await.unwrap();
        let id = not_written(&rig.state_file(), &rows, &questions()).unwrap();
        std::fs::write(rig.state_file(), "{").unwrap();
        let mut wait = std::pin::pin!(over(&rig.transcript, &id));
        let early = tokio::time::timeout(GONE * 3, &mut wait).await;
        assert!(early.is_err(), "{early:?}");
        // It is looked at once it can be read.
        rig.goes_on();
        let end = tokio::time::timeout(Duration::from_secs(10), wait).await;
        assert_eq!(end.expect("it ends"), None);
    }

    #[tokio::test]
    async fn a_hook_goes_by_the_calls_id_once_that_is_written() {
        let rig = Rig::new(true).await;
        rig.waits_unwritten(&questions());
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        let id = rig.marked().unwrap();
        rig.opens("t1");
        until(|| rig.marked().as_deref() == Some("t1")).await;
        // Sent to it by the id from before.
        let red = color("Red");
        let session = async {
            assert!(heard(c).await.contains("Red"));
            rig.answered("t1", json!({"Which color?": "Red"}));
        };
        let (r, ()) = tokio::join!(rig.answer(&id, &red), session);
        assert!(r.ok, "{r:?}");
    }

    #[tokio::test]
    async fn a_hook_that_came_back_has_its_dialog_that_is_not_written() {
        let rig = Rig::new(true).await;
        rig.waits_unwritten(&questions());
        let first = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        let id = rig.marked().unwrap();
        drop(first);
        until(|| rig.marked().is_none()).await;
        let second = rig.again(&rig.input(), Some(&id)).await;
        until(|| rig.marked().as_ref() == Some(&id)).await;
        drop(second);
        until(|| rig.marked().is_none()).await;
        rig.opens("t1");
        let third = rig.again(&rig.input(), Some(&id)).await;
        until(|| rig.marked().as_deref() == Some("t1")).await;
        rig.answered("t1", json!({"Which color?": "Blue"}));
        let said = words(&heard(third).await);
        assert_eq!(said, [Word::Beside("t1".into()), Word::LetGo]);
    }

    /// Nothing is shown for a hook until exactly one open dialog is its own.
    #[tokio::test]
    async fn a_hook_waits_for_its_own_dialog_and_no_other() {
        let rig = Rig::new(true).await;
        let mut other = questions();
        other[0]["question"] = json!("Which size?");
        rig.asks("t0", other);
        let _c = rig.hook(&rig.input()).await;
        // Many looks long.
        tokio::time::sleep(LOOK * 15).await;
        assert_eq!(rig.marked(), None, "another dialog");
        rig.opens("t1");
        until(|| rig.marked().is_some()).await;
        assert_eq!(rig.marked().as_deref(), Some("t1"));

        let rig = Rig::new(true).await;
        rig.opens("t1");
        rig.opens("t2");
        let _c = rig.hook(&rig.input()).await;
        tokio::time::sleep(LOOK * 15).await;
        assert_eq!(rig.marked(), None, "one of two");
        rig.answered("t1", json!({"Which color?": "Blue"}));
        until(|| rig.marked().is_some()).await;
        assert_eq!(rig.marked().as_deref(), Some("t2"));
    }

    /// The plugin is there twice, say: the later hook has the dialog, and the earlier one's end
    /// takes nothing from it.
    #[tokio::test]
    async fn a_second_hook_for_a_dialog_stays_when_the_first_ends() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let first = rig.waiting("t1").await;
        let second = rig.hook(&rig.input()).await;
        assert_eq!(heard(first).await, "");
        until(|| rig.marked().as_deref() == Some("t1")).await;
        let red = color("Red");
        let session = async {
            assert_ne!(heard(second).await, "");
            rig.answered("t1", json!({"Which color?": "Red"}));
        };
        let (r, ()) = tokio::join!(rig.answer("t1", &red), session);
        assert!(r.ok, "{r:?}");
    }

    /// It runs on another machine next, without its dialog.
    #[tokio::test]
    async fn a_session_a_move_stopped_takes_no_answer() {
        use crate::fleet::claude::lock;
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        let (sid, red) = ("dialogs-test-moving", color("Red"));
        lock::set_moving(sid, "mini-1");
        lock::set_move_stopped(sid);
        let d = rig.profiles.dialogs();
        let answer = d.answer(sid, &rig.transcript, "t1", &red, &[], (&rig.images, None));
        let r = answer.await;
        lock::clear_moving(sid);
        assert_eq!((r.ok, r.error.as_deref()), (false, Some(STOPPED_FOR_MOVE)));
        assert_eq!(
            rig.marked().as_deref(),
            Some("t1"),
            "nothing was handed over"
        );
        drop(c);
    }

    #[tokio::test]
    async fn stopping_the_agent_lets_every_hook_go() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.waiting("t1").await;
        rig.listener.abort();
        assert_eq!(heard(c).await, "");
        until(|| !rig.profiles.dialogs().listening()).await;
    }

    /// All a hook that comes back is told, word by word.
    fn words(said: &str) -> Vec<Word> {
        (said.lines().map(serde_json::from_str))
            .collect::<Result<_, _>>()
            .unwrap()
    }

    /// Which of the two it was the hook can only tell by that word.
    #[tokio::test]
    async fn a_hook_that_comes_back_is_told_when_it_is_not_to() {
        let beside = Word::Beside("t1".into());
        let rig = Rig::new(true).await;
        rig.opens("t1");
        // Another hook has the dialog, then it is answered in the session.
        let first = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        let second = rig.again(&rig.input(), None).await;
        assert_eq!(words(&heard(first).await), [beside.clone(), Word::LetGo]);
        until(|| rig.marked().is_some()).await;
        rig.answered("t1", json!({"Which color?": "Blue"}));
        assert_eq!(words(&heard(second).await), [beside.clone(), Word::LetGo]);
        // None of this agent's.
        let mut input = rig.input();
        input["session_id"] = json!("bbbbbbbb-0000-4000-8000-000000000002");
        let other = rig.again(&input, None).await;
        assert_eq!(words(&heard(other).await), [Word::LetGo]);

        let rig = Rig::new(true).await;
        rig.opens("t1");
        let c = rig.again(&rig.input(), None).await;
        until(|| rig.marked().is_some()).await;
        rig.listener.abort();
        assert_eq!(words(&heard(c).await), [beside], "the agent stopped");
    }

    #[tokio::test]
    async fn an_agent_that_serves_no_dialogs_says_so() {
        let rig = Rig::new(false).await;
        rig.opens("t1");
        let on = Serves {
            dialogs: false,
            prompts: Some(Arc::new(|| Box::pin(async { None }))),
        };
        let (profiles, fleet) = (rig.profiles.clone(), rig.fleet.clone());
        let listener = tokio::spawn(listen(profiles, fleet, on, Arc::default()));
        until(|| rig.profiles.dialogs().listening()).await;
        let c = rig.again(&rig.input(), None).await;
        assert_eq!(words(&heard(c).await), [Word::LetGo]);
        listener.abort();
    }

    /// The hook says which dialog it was beside: no other is given to it, whatever that asks.
    #[tokio::test]
    async fn a_hook_that_came_back_has_its_own_dialog_or_none() {
        let rig = Rig::new(true).await;
        rig.opens("t1");
        rig.opens("t2");
        let c = rig.again(&rig.input(), Some("t1")).await;
        until(|| rig.marked().as_deref() == Some("t1")).await;
        rig.answered("t1", json!({"Which color?": "Blue"}));
        heard(c).await;
        let c = rig.again(&rig.input(), Some("t1")).await;
        assert_eq!(words(&heard(c).await), [Word::LetGo], "t2 is open");
        assert_eq!(rig.marked(), None);
    }

    #[tokio::test]
    async fn the_socket_is_this_users_alone_and_gone_when_it_is_off() {
        use std::os::unix::fs::PermissionsExt;
        let mode = |p: &Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        let rig = Rig::new(true).await;
        let path = socket(&rig.fleet);
        assert_eq!((mode(&path), mode(&rig.fleet)), (0o600, 0o700));
        rig.listener.abort();
        let off = listen(
            rig.profiles.clone(),
            rig.fleet.clone(),
            Serves::default(),
            Arc::default(),
        );
        let off = tokio::spawn(off);
        until(|| !path.exists()).await;
        off.abort();
        // A folder others can look into is not used.
        let open = rig.f.root().join("open/fleet");
        std::fs::create_dir_all(&open).unwrap();
        for dir in [&open, open.parent().unwrap()] {
            std::fs::set_permissions(dir, std::fs::Permissions::from_mode(0o755)).unwrap();
        }
        assert!(bind(&open, &socket(&open)).is_err());
    }

    #[test]
    fn an_image_goes_as_a_path_in_the_words_that_name_it() {
        let d = tempfile::tempdir().unwrap();
        let img = |id| PastedImage {
            id,
            ext: "png".into(),
            data: "b25l".into(),
        };
        let mut answers = color("Red");
        answers[0].note = Some("like [Image #2]".into());
        let dir = d.path().join("img");
        let out = with_images(&answers, &[img(2)], &dir).unwrap();
        let note = out[0].note.as_deref().unwrap();
        assert!(
            note.starts_with("like [Image #2] [Image: source: "),
            "{note}"
        );
        assert!(with_images(&answers, &[img(2), img(3)], &dir).is_err());
    }

    /// It has read the line and gone before the agent closes its side, which macOS calls an error.
    #[tokio::test]
    async fn a_hook_that_is_quick_to_leave_was_handed_its_answer() {
        use std::io::{Error, ErrorKind, Result};
        use std::pin::Pin;
        use std::task::{Context, Poll};
        struct Left(Vec<u8>);
        impl tokio::io::AsyncWrite for Left {
            fn poll_write(
                mut self: Pin<&mut Self>,
                _: &mut Context,
                b: &[u8],
            ) -> Poll<Result<usize>> {
                self.0.extend_from_slice(b);
                Poll::Ready(Ok(b.len()))
            }
            fn poll_flush(self: Pin<&mut Self>, _: &mut Context) -> Poll<Result<()>> {
                Poll::Ready(Ok(()))
            }
            fn poll_shutdown(self: Pin<&mut Self>, _: &mut Context) -> Poll<Result<()>> {
                Poll::Ready(Err(Error::from(ErrorKind::NotConnected)))
            }
        }
        let mut hook = Left(Vec::new());
        assert!(hand(&mut hook, &Say::Answer(Given::default()))
            .await
            .is_ok());
        assert!(hook.0.ends_with(b"\n"));
    }
}
