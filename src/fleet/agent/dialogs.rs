//! Answers to a session's question dialog, question by question.
//!
//! Claude Code runs the pooltime plugin's hook (`pooltime agent dialog-hook`) beside an open
//! `AskUserQuestion` dialog, which stays usable. The hook hands its input to the agent over
//! [`socket`] and waits. The agent finds the dialog's id in the session's transcript, keeps the
//! hook until an answer for that very dialog comes ([`Dialogs::answer`]), and lets it go, with no
//! answer, once the dialog was answered elsewhere: Claude Code tells the hook nothing of that. A
//! hook that is let go prints nothing, which leaves the dialog as it is.
//!
//! A hook outlives this agent: when the connection ends without a [`Word::LetGo`], the agent stopped
//! (an update, say), and the hook comes back to the next one ([`Hello::again`]).
//!
//! The transcript has an open dialog only because the plugin has a `PreToolUse` hook for the tool
//! too (one that does nothing): without any, Claude Code 2.1.358 writes it once it is answered.
//!
//! The socket is this user's alone: it is in the fleet folder (0700), only its owner may open it
//! (0600), and a caller of another user is turned away. What goes over it is never logged.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicBool, AtomicU64, Ordering};
use std::sync::{Arc, Mutex, MutexGuard};
use std::time::{Duration, Instant, SystemTime};

use anyhow::Context;
use pooltime_plugin::Question;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncReadExt, AsyncWriteExt, BufReader};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::net::{UnixListener, UnixStream};
use tokio::sync::{oneshot, Notify};

use super::profiles::ProfileSet;
use super::prompts::Asked;
use crate::fleet::claude::peek::{self, DialogDone, DialogRows};
use crate::fleet::dialog::{self, DialogAnswer, Given};
use crate::fleet::prompt;
use crate::fleet::proto::{
    CommandResult, PastedImage, SessionInfo, ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, MOVED_ON,
    NO_HOOK, STOPPED_FOR_MOVE,
};

/// The most a hook's line may be, either way (Claude Code's own limit on the questions is far
/// below).
pub const MAX_LINE: u64 = 1 << 20;
/// How long a hook may take to say what it is for.
const HELLO: Duration = Duration::from_secs(5);
/// How long the transcript may take to show the dialog a hook was started for.
pub const FIND: Duration = Duration::from_secs(30);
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
    /// It is beside a question dialog and comes back when this agent stops, so it is told each
    /// [`Word`]. One of an older pooltime takes any line but the answer for the end.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub again: bool,
    /// The dialog it is beside, where it knows that from before.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub dialog: Option<String>,
}

/// What a hook beside a question dialog that comes back ([`Hello::again`]) is told, on a line,
/// besides the answer. A connection that ends without the answer or [`Word::LetGo`] was cut off: the
/// agent stopped. An older agent says neither, whatever ends it.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Word {
    /// It waits beside this dialog.
    Beside(String),
    /// There is nothing to wait for here: it is not to come back.
    LetGo,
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
    /// Gone once an answer was taken: the first one counts.
    give: Option<oneshot::Sender<Taken>>,
}

/// A dialog whose hook went off with an answer lately.
struct Handed {
    by: Option<String>,
    session: String,
    raw: Value,
    shown: Vec<Question>,
    at: Instant,
}

/// An answer on its way to a hook, and where to say that the hook has it.
type Taken = (Given, oneshot::Sender<()>);

/// The hooks waiting on this machine, by their dialog's id.
#[derive(Default)]
pub struct Dialogs {
    held: Mutex<HashMap<String, Held>>,
    handed: Mutex<HashMap<String, Handed>>,
    hooks: AtomicU64,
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

    /// Say on each session which dialog of it a hook waits beside: one of them where hooks wait
    /// beside several, and that there are several.
    pub fn mark(&self, sessions: &mut [SessionInfo]) {
        let held = self.held();
        for (id, h) in held.iter().filter(|(_, h)| h.give.is_some()) {
            if let Some(s) = sessions.iter_mut().find(|s| s.is(&h.session)) {
                s.dialogs |= s.dialog_hook.replace(id.clone()).is_some();
            }
        }
    }

    /// Answer the dialog `id` of `session`, which has its transcript at `transcript`: to the hook that
    /// waits beside it, once it is made sure that this dialog is the open one. Says so when it was
    /// answered in the session first, also while the answer was on its way. `by`: whose it is.
    pub async fn answer(
        &self,
        session: &str,
        transcript: &Path,
        id: &str,
        answers: &[DialogAnswer],
        images: &[PastedImage],
        (image_dir, by): (&Path, Option<&str>),
    ) -> CommandResult {
        if crate::fleet::claude::lock::refuse_reply_if_stopped(&[session]).is_err() {
            return CommandResult::err(STOPPED_FOR_MOVE);
        }
        let rows = read(transcript).await;
        let Some(rows) = rows else {
            return CommandResult::err(NO_HOOK);
        };
        if let Some(d) = rows.done.iter().find(|d| d.id == id) {
            // The same answer, sent again because nobody heard that it got in.
            let shown = peek::questions(&serde_json::json!({"questions": d.raw}));
            return match dialog::given(&d.raw, &shown, answers) {
                Ok(given) if d.was(&given) => took(),
                _ => CommandResult::err(ANSWERED_FIRST),
            };
        }
        if !rows.open.iter().any(|(open, _)| open == id) {
            return CommandResult::err(MOVED_ON);
        }
        let bad = |why: String| CommandResult::err(format!("{BAD_ANSWER}: {why}"));
        if let Some((raw, shown)) = self.on_its_way(id) {
            // An answer went in already: whether it is this one shows in the session.
            return match dialog::given(&raw, &shown, answers) {
                Ok(given) => confirmed(transcript, id, &given, CONFIRM).await,
                Err(why) => bad(why),
            };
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
            if let Err(why) = dialog::places(&h.shown, answers) {
                return bad(why);
            }
            let given = with_images(answers, images, image_dir)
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
        let sent = give.is_some_and(|g| g.send((given.clone(), told)).is_ok());
        if !sent || has.await.is_err() {
            // It ended meanwhile, with nothing printed.
            return CommandResult::err(NO_HOOK);
        }
        confirmed(transcript, id, &given, CONFIRM).await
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
        let done = rows.and_then(|r| r.done.into_iter().find(|d| d.id == id));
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
    /// Those beside question dialogs (`[dialogs] answers`).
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
    }) = serde_json::from_str(&line)
    else {
        return;
    };
    let dirs = profiles.all().iter().map(|p| p.dir.clone()).collect();
    if prompt::call(&hook).is_some() {
        let Some(reach) = on.prompts else { return };
        if !says || !prompt::plain(&line) {
            return;
        }
        let write = tokio::sync::Mutex::new(write);
        let held = async {
            let whose = move || whose(&hook, dirs).map(|asked| (hook, asked));
            if let Some((hook, asked)) = super::prompts::in_time(whose).await {
                let prompts = profiles.prompts().clone();
                let ways = (&reach, changed);
                super::prompts::serve(&prompts, asked, &hook, &write, &mut read, ways).await;
            }
        };
        // In the same task: an agent that hangs is silent. The first beat, "the agent takes this
        // one", goes out before anything else, not only when the look at the files is slow enough:
        // what the agent says must not depend on timing.
        if write.lock().await.write_all(b"\n").await.is_err() {
            return;
        }
        tokio::select! {
            biased;
            () = held => {}
            () = beat(&write) => {}
        }
        return;
    }
    let hook = Hook {
        hook,
        again,
        dialog,
    };
    let its = (profiles, dirs, changed);
    let answered = on.dialogs && beside(hook, &mut read, &mut write, its).await;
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
}

/// Keeps the hook until its dialog is answered, here or elsewhere, or it is gone. Whether it was
/// handed an answer.
async fn beside(
    Hook {
        hook,
        again,
        dialog,
    }: Hook,
    read: &mut BufReader<tokio::io::Take<OwnedReadHalf>>,
    write: &mut OwnedWriteHalf,
    (profiles, dirs, changed): (&ProfileSet, Vec<PathBuf>, &Notify),
) -> bool {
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
            Some(id) => still(&transcript, &raw, &id).await.then_some(id),
            None => Some(find(&transcript, &raw).await),
        }
    };
    let id = tokio::select! {
        id = tokio::time::timeout(FIND, its) => id.ok().flatten(),
        () = gone(read) => None,
    };
    let Some(id) = id else { return false };
    if again && say(write, &Word::Beside(id.clone())).await.is_err() {
        return false;
    }
    let (give, mut taken) = oneshot::channel();
    let shown = peek::questions(&serde_json::json!({"questions": raw}));
    let dialogs = profiles.dialogs().clone();
    let hook = dialogs.hooks.fetch_add(1, Ordering::Relaxed);
    dialogs.held().insert(
        id.clone(),
        Held {
            hook,
            session: session.clone(),
            raw,
            shown,
            by: None,
            give: Some(give),
        },
    );
    let _held = Release {
        dialogs: &dialogs,
        id: &id,
        hook,
        changed,
    };
    changed.notify_one();
    tracing::debug!(%session, "a hook waits beside a dialog");
    tokio::select! {
        biased;
        t = &mut taken => {
            if let Ok((given, told)) = t {
                // Before it has it: from here on another answer would be one too many.
                if let Some(h) = dialogs.held().get(&id).filter(|h| h.hook == hook) {
                    let handed = Handed {
                        by: h.by.clone(),
                        session: h.session.clone(),
                        raw: h.raw.clone(),
                        shown: h.shown.clone(),
                        at: Instant::now(),
                    };
                    dialogs.handed().insert(id.clone(), handed);
                }
                if hand(write, &given).await.is_err() {
                    dialogs.handed().remove(&id);
                } else {
                    let _ = told.send(());
                    return true;
                }
            }
        }
        () = over(&transcript, &id) => {
            tracing::debug!(%session, "a dialog was answered elsewhere; its hook ends");
        }
        () = gone(read) => {}
    }
    false
}

async fn say(write: &mut OwnedWriteHalf, word: &Word) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(word)?;
    line.push(b'\n');
    Ok(write.write_all(&line).await?)
}

async fn hand(write: &mut OwnedWriteHalf, given: &Given) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(given)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    write.shutdown().await?;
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
fn whose(hook: &Value, dirs: Vec<PathBuf>) -> Option<Asked> {
    let text = |k: &str| hook.get(k).and_then(Value::as_str);
    let transcript = Path::new(text("transcript_path")?).canonicalize().ok()?;
    let dir = dirs.into_iter().find(|d| {
        let projects = d.join("projects").canonicalize();
        projects.is_ok_and(|p| transcript.starts_with(p))
    })?;
    Some(Asked {
        session: peek::canonical_session(&dir, text("session_id")?)?,
        dir,
        transcript,
    })
}

/// The questions' own texts.
fn names(raw: &Value) -> Option<Vec<&str>> {
    let all = raw.as_array()?.iter();
    all.map(|q| q.get("question")?.as_str()).collect()
}

/// Wait for the transcript to show exactly one open dialog with these questions: its id. The hook
/// isn't told it, and an answered one with the same words may be just before it.
async fn find(transcript: &Path, raw: &Value) -> String {
    let mut watch = Changes::default();
    loop {
        if watch.changed(transcript) {
            let rows = read(transcript).await.unwrap_or_default();
            if let Some(id) = only_open(&rows, raw) {
                return id;
            }
        }
        tokio::time::sleep(LOOK).await;
    }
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
/// another one in the same words may be by now, which is not its own.
async fn still(transcript: &Path, raw: &Value, id: &str) -> bool {
    loop {
        if let Some(rows) = read(transcript).await {
            return (rows.open.iter()).any(|(open, q)| open == id && same(q, raw));
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Resolves when the dialog `id` is open no more.
async fn over(transcript: &Path, id: &str) {
    let mut watch = Changes::default();
    loop {
        if watch.changed(transcript) {
            // One that can't be read now says nothing.
            let rows = read(transcript).await;
            if rows.is_some_and(|r| !r.open.iter().any(|(open, _)| open == id)) {
                return;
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
        async fn again(&self, input: &Value, dialog: Option<&str>) -> UnixStream {
            let hello = Hello {
                hook: input.clone(),
                says: false,
                again: true,
                dialog: dialog.map(str::to_owned),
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

        /// The session as it is reported.
        fn reported(&self) -> SessionInfo {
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
}
