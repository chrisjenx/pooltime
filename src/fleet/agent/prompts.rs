//! Allow and Deny for a session's permission prompt, from a view.
//!
//! Claude Code runs the pooltime plugin's hook (`pooltime agent dialog-hook --prompts`) when it
//! asks for a permission. As with a question dialog ([`super::dialogs`]), the hook hands over its input and
//! waits, the prompt stays usable, and the hook goes with nothing said once the prompt was answered
//! elsewhere.
//!
//! What a hook prints reaches the one prompt it was started for and no other: Claude Code matches
//! the two. So an answer goes to a hook by the id made for it here, and only with the
//! [`PermissionPrompt::digest`] of the very call the view was shown.
//!
//! Three things about Claude Code (2.1.358, `docs/spikes.md`):
//! - It doesn't tell a hook that its prompt was answered. The session's own status does, and the
//!   call's result in the transcript ([`Watch`]).
//! - It shows the prompt of a subagent in the background only when its hooks are done: a hook that
//!   waits hides it. Such a hook is kept only while the owner sees the prompt elsewhere, and could not
//!   see it in the session: the fleet server lists it ([`Reach`]), which is asked again and again, and
//!   nobody has the session open ([`Watch::unwatched`]). Until then, the session is reported as one
//!   that stands at the prompt ([`Prompts::mark`]). On any doubt the hook goes, and Claude Code shows
//!   the prompt.
//! - Hooks run too where nothing can be asked, and what waits for them then is the session: a hook of
//!   the session itself is kept only once the session shows a prompt ([`SHOWS`]).
//!
//! An agent that stops, as for every update, leaves the hook without a word, and it comes to the next
//! one with what this one knew of its prompt ([`Kept`]). It takes the prompt up under the same id only
//! where nothing says that it is over ([`serve`]). A hook that hides its prompt waits no longer for that
//! agent than for a word of one that hangs ([`SILENT`]).
//!
//! What a prompt says is only in memory, and is never logged. The fleet server counts its [`Kind`], which
//! has no value of it.

use std::collections::{HashMap, HashSet};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, OnceLock};
use std::time::{Duration, Instant, SystemTime};

use futures_util::future::BoxFuture;
use serde::{Deserialize, Serialize};
use serde_json::Value;
use tokio::io::{AsyncBufReadExt, AsyncWriteExt, BufReader, Take};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{mpsc, oneshot};

use super::dialogs::{gone, say, Changes, Word, CONFIRM, LOOK, PRINTS, SILENT};
use crate::fleet::claude::peek::{self, CallRows};
use crate::fleet::prompt::{self, Verdict, DENIED};
use crate::fleet::prompt_kind::{self, Kind};
use crate::fleet::proto::{
    AskedBefore, CommandResult, PermissionPrompt, PromptCounted, SessionInfo, SessionState,
    SessionStatus, ANSWERED_FIRST, ANSWER_UNSURE, BAD_ANSWER, MOVED_ON, NO_HOOK, STOPPED_FOR_MOVE,
};

/// How long the session may take to show the prompt a hook was started for.
const SHOWS: Duration = if cfg!(test) {
    Duration::from_secs(1)
} else {
    Duration::from_secs(10)
};
/// How long the fleet server may take to list a prompt that the session doesn't show meanwhile.
const LISTED: Duration = if cfg!(test) {
    Duration::from_secs(2)
} else {
    Duration::from_secs(15)
};
/// How often it is asked whether it still does.
const ASK: Duration = if cfg!(test) {
    Duration::from_millis(40)
} else {
    Duration::from_secs(3)
};
/// How long an allowed call is watched for what says otherwise: a No in the session at the same
/// moment, which its transcript has only a little later, or a subagent's prompt coming up after all.
const SETTLE: Duration = if cfg!(test) {
    Duration::from_millis(200)
} else {
    Duration::from_secs(2)
};
/// The most that a look at a session's files may take: on a disk that hangs, the hook has to go.
const READ: Duration = if cfg!(test) {
    Duration::from_millis(500)
} else {
    Duration::from_secs(5)
};
/// How long a hook may take to say that it uses the answer it was handed. It has gone by then
/// ([`SILENT`]).
const WORD: Duration = SILENT.saturating_add(Duration::from_secs(2));
/// For how long a call counts as asked before ([`AskedBefore`]), in ms.
const BEFORE: u64 = 10 * 60 * 1000;
/// The most calls that are kept for that.
const MAX_LATELY: usize = 1000;
/// What a session at a permission prompt waits for, as Claude Code says it.
const AT_A_PROMPT: &str = "permission prompt";

/// Asks the fleet server which prompts of this machine it lists for the owner's views. `None` when it
/// can't be reached, or doesn't know the question.
pub type Reach = Arc<dyn Fn() -> BoxFuture<'static, Option<Vec<String>>> + Send + Sync>;

/// A hook that waits beside a prompt.
struct Held {
    /// As the fleet names the session.
    session: String,
    shown: PermissionPrompt,
    /// [`prompt::same`].
    same: String,
    kind: Option<Kind>,
    watch: Watch,
    /// The session doesn't show it while the hook waits.
    unseen: bool,
    /// Gone once an answer was taken: the first one counts.
    give: Option<oneshot::Sender<Taken>>,
}

/// An answer on its way to a hook, and where to say what the hook does with it. Dropped when that is
/// nothing.
type Taken = (Verdict, oneshot::Sender<Heard>);

/// What is heard of a hook that was handed an answer.
#[derive(Clone, Copy, Debug, PartialEq)]
enum Heard {
    /// That it gives it to Claude Code now.
    Prints,
    /// Nothing, for too long.
    None,
}

/// A call that was asked for lately.
struct Lately {
    /// [`prompt::same`].
    same: String,
    at: u64,
    allowed_at: Option<u64>,
}

/// What an agent knows of a prompt and the next one couldn't find out. The hook keeps it for that one
/// ([`super::dialogs::Word::Kept`]), and gives it back as it is.
#[derive(Debug, Serialize, Deserialize)]
pub struct Kept {
    id: String,
    /// Of the prompt that this is about.
    digest: String,
    asked_at: u64,
    asked_before: Option<AskedBefore>,
    /// As in [`Watch`], and the rest as in [`Transcript`].
    before: Option<HashSet<String>>,
    path: PathBuf,
    old: HashMap<PathBuf, Stamp>,
    len: u64,
}

impl Kept {
    /// `None` where it is of another prompt or conversation, or not what an agent wrote.
    fn read(v: Value, digest: &str, path: &Path) -> Option<Kept> {
        let k: Kept = serde_json::from_value(v).ok()?;
        let hex = k.id.strip_prefix('p')?;
        let own = hex.len() == 16 && hex.bytes().all(|b| b.is_ascii_hexdigit());
        (own && k.digest == digest && k.path == path).then_some(k)
    }

    fn word(shown: &PermissionPrompt, watch: &Watch) -> Option<Word> {
        let t = &watch.transcript;
        let kept = Kept {
            id: shown.id.clone(),
            digest: shown.digest.clone(),
            asked_at: shown.asked_at,
            asked_before: shown.asked_before,
            before: watch.before.clone(),
            path: t.path.clone(),
            old: t.old.clone(),
            len: t.len,
        };
        serde_json::to_value(kept).ok().map(Word::Kept)
    }
}

/// The hooks waiting on this machine, by their prompt's id, and what was asked lately.
#[derive(Default)]
pub struct Prompts {
    held: Mutex<HashMap<String, Held>>,
    lately: Mutex<Vec<Lately>>,
    counts: OnceLock<mpsc::Sender<PromptCounted>>,
}

impl std::fmt::Debug for Prompts {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        write!(f, "Prompts({} waiting)", self.held().len())
    }
}

impl Prompts {
    fn held(&self) -> MutexGuard<'_, HashMap<String, Held>> {
        self.held.lock().unwrap_or_else(|e| e.into_inner())
    }

    fn lately(&self) -> MutexGuard<'_, Vec<Lately>> {
        self.lately.lock().unwrap_or_else(|e| e.into_inner())
    }

    /// From now on, what is to be counted goes to `to`. What it has no room for is left out.
    pub fn count_to(&self, to: mpsc::Sender<PromptCounted>) {
        let _ = self.counts.set(to);
    }

    /// `allowed`: what the owner answered from a view; `None` when the prompt came up.
    fn count(&self, session: &str, kind: Option<&Kind>, allowed: Option<bool>) {
        if let (Some(to), Some(kind)) = (self.counts.get(), kind) {
            let _ = to.try_send(PromptCounted {
                session_id: session.to_owned(),
                kind: kind.clone(),
                allowed,
            });
        }
    }

    /// Whether the call `same` was asked for before `now`, not long ago; from now on it was.
    fn asked(&self, same: String, now: u64) -> Option<AskedBefore> {
        let mut all = self.lately();
        all.retain(|l| now.saturating_sub(l.at) < BEFORE);
        let its = || all.iter().filter(|l| l.same == same);
        let before = AskedBefore {
            times: its().count() as u32,
            allowed_at: its().filter_map(|l| l.allowed_at).max(),
        };
        if all.len() >= MAX_LATELY {
            all.remove(0);
        }
        all.push(Lately {
            same,
            at: now,
            allowed_at: None,
        });
        (before.times > 0).then_some(before)
    }

    fn allowed(&self, same: &str, now: u64) {
        let mut all = self.lately();
        if let Some(l) = all.iter_mut().rfind(|l| l.same == same) {
            l.allowed_at = Some(now);
        }
    }

    /// Say on each session which prompts of it take an answer, the oldest first: their ids alone. One
    /// that the session doesn't show makes it a session at a permission prompt all the same.
    pub fn mark(&self, sessions: &mut [SessionInfo]) {
        for s in sessions {
            let its = self.of(&|id| s.is(id));
            s.prompt_hooks = its.iter().map(|p| p.id.clone()).collect();
            let unseen = |p: &&PermissionPrompt| self.held().get(&p.id).is_some_and(|h| h.unseen);
            let Some(p) = its.iter().find(unseen) else {
                continue;
            };
            // It may stand at something it does show.
            if s.status != Some(SessionStatus::Waiting) {
                s.state = SessionState::Blocked;
                s.status = Some(SessionStatus::Waiting);
                s.waiting_for = Some(AT_A_PROMPT.into());
                s.needs = Some(prompt::needs(p));
                s.activity = None;
            }
        }
    }

    /// Let the hooks of `session` go, with nothing said: what is done with it next cuts them off, or
    /// (`unseen`: only those) shows it to somebody.
    pub fn let_go(&self, session: &str, unseen: bool) {
        // A dropped sender is what they hear.
        (self.held()).retain(|_, h| h.session != session || (unseen && !h.unseen));
    }

    /// The hooks of `session` there are now, for [`Prompts::let_go_these`].
    pub fn hooks_of(&self, session: &str) -> HashSet<String> {
        let held = self.held();
        let its = held.iter().filter(|(_, h)| h.session == session);
        its.map(|(id, _)| id.clone()).collect()
    }

    /// [`Prompts::let_go`] for the hooks `ids` alone: one that came since stays.
    pub fn let_go_these(&self, ids: &HashSet<String>) {
        self.held().retain(|id, _| !ids.contains(id));
    }

    /// The prompts of `session` that take an answer, the oldest first.
    pub fn list(&self, session: &str) -> Vec<PermissionPrompt> {
        self.of(&|id| id == session)
    }

    fn of(&self, session: &dyn Fn(&str) -> bool) -> Vec<PermissionPrompt> {
        let held = self.held();
        let its = held
            .values()
            .filter(|h| h.give.is_some() && session(&h.session));
        let mut all: Vec<PermissionPrompt> = its.map(|h| h.shown.clone()).collect();
        all.sort_by(|a, b| (a.asked_at, &a.id).cmp(&(b.asked_at, &b.id)));
        all
    }

    /// Give the prompt `id` of `session` the owner's answer, which was made on what its digest says.
    pub async fn answer(&self, session: &str, id: &str, verdict: Verdict) -> CommandResult {
        let allow = verdict.allow;
        if crate::fleet::claude::lock::refuse_reply_if_stopped(&[session]).is_err() {
            return CommandResult::err(STOPPED_FOR_MOVE);
        }
        let (watch, same, kind) = match self.held().get(id) {
            Some(h) if h.session == session && h.shown.digest == verdict.digest => {
                if allow && !h.shown.allowable {
                    let why = "not all of that prompt can be shown";
                    return CommandResult::err(format!("{BAD_ANSWER}: {why}"));
                }
                (h.watch.clone(), h.same.clone(), h.kind.clone())
            }
            _ => return CommandResult::err(MOVED_ON),
        };
        // Now, not at the last look.
        if watch.over().await {
            return CommandResult::err(ANSWERED_FIRST);
        }
        let give = match self.held().get_mut(id) {
            // Let go meanwhile, and answered by nobody.
            None => return CommandResult::err(NO_HOOK),
            Some(h) => h.give.take(),
        };
        let Some(give) = give else {
            return CommandResult::err(ANSWERED_FIRST);
        };
        let (told, has) = oneshot::channel();
        // An error: it ended meanwhile, or wouldn't have the answer, with nothing printed.
        let word = match give.send((verdict, told)) {
            Ok(()) => has.await.ok(),
            Err(_) => None,
        };
        let r = match word {
            Some(Heard::Prints) => watch.confirmed(allow, CONFIRM).await,
            Some(Heard::None) => CommandResult::err(ANSWER_UNSURE),
            None => CommandResult::err(NO_HOOK),
        };
        if r.ok {
            self.count(session, kind.as_ref(), Some(allow));
        }
        if r.ok && allow {
            self.allowed(&same, crate::util::now_ms());
        }
        r
    }
}

#[cfg(test)]
#[test]
fn a_hook_that_came_since_stays() {
    let prompts = Prompts::default();
    prompts.hold("s1", false);
    let before = prompts.hooks_of("s1");
    prompts.hold("s1", false);
    prompts.let_go_these(&before);
    assert_eq!(prompts.list("s1").len(), 1);
}

#[cfg(test)]
impl Prompts {
    /// A hook beside a prompt of `session`, which only [`Prompts::let_go`] ends.
    pub(crate) fn hold(&self, session: &str, unseen: bool) {
        let shown = PermissionPrompt {
            id: format!("p{}", crate::util::random_hex(4)),
            allowable: true,
            ..PermissionPrompt::default()
        };
        let watch = Watch {
            sessions: PathBuf::new(),
            runs: session.to_owned(),
            transcript: Transcript::default(),
            asked_at: 0,
            tool: "Bash".into(),
            input: Value::Null,
            before: Some(HashSet::new()),
            unseen,
        };
        let held = Held {
            session: session.to_owned(),
            shown: shown.clone(),
            same: String::new(),
            kind: None,
            watch,
            unseen,
            give: Some(oneshot::channel().0),
        };
        self.held().insert(shown.id, held);
    }
}

/// Where to see whether a prompt is still open.
#[derive(Clone)]
struct Watch {
    /// Claude Code's `sessions` folder, with a file for each of its processes.
    sessions: PathBuf,
    /// The session as Claude Code names it now.
    runs: String,
    transcript: Transcript,
    /// When the prompt came, in ms.
    asked_at: u64,
    tool: String,
    input: Value,
    /// The same call from before: over and done with when the prompt came. `None` when that couldn't be
    /// read: which result is this one's can't be told then.
    before: Option<HashSet<String>>,
    /// It is a subagent's: the session's own status says nothing of it.
    unseen: bool,
}

impl Watch {
    async fn process(&self) -> Option<Process> {
        let (dir, runs) = (self.sessions.clone(), self.runs.clone());
        in_time(move || process(&dir, &runs)).await
    }

    /// Whether the session stands at a permission prompt. `None` when nothing says so.
    async fn waits(&self) -> Option<bool> {
        self.process().await.map(|p| p.waits)
    }

    /// Whether Claude Code says that nobody has the session open.
    async fn unwatched(&self) -> bool {
        self.process().await.is_some_and(|p| p.unwatched)
    }

    /// The call's rows that came since, and how many of it are open. `None` when that couldn't be read.
    async fn rows(&self) -> Option<CallRows> {
        let mut rows = calls(&self.transcript, &self.tool, &self.input).await?;
        let before = |d: &peek::CallDone| match &self.before {
            Some(b) => b.contains(&d.id),
            None => d.at.is_some_and(|at| at < self.asked_at),
        };
        rows.done.retain(|d| !before(d));
        rows.lost
            .retain(|id| self.before.as_ref().is_none_or(|b| !b.contains(id)));
        Some(rows)
    }

    /// Whether the call has a result since.
    async fn done(&self) -> bool {
        let rows = self.rows().await;
        // One of two alike that is still open could be this one.
        rows.is_some_and(|r| r.open == 0 && !r.done.is_empty())
    }

    /// Whether a call like it has a result since, whichever that is, or that can't be told.
    async fn any_done(&self) -> bool {
        let rows = self.rows().await;
        rows.is_none_or(|r| !r.done.is_empty() || !r.lost.is_empty())
    }

    async fn over(&self) -> bool {
        (!self.unseen && self.waits().await == Some(false)) || self.done().await
    }

    /// Resolves when a prompt that the session doesn't show has to be shown there: the owner doesn't
    /// see it elsewhere soon, or no more, or somebody has the session open, or it is about to move.
    /// `returned`: its hook had an agent before this one, whose report the server may still go by.
    async fn until_shown_there(&self, session: &str, id: &str, reach: &Reach, returned: bool) {
        let listed = async {
            let until = Instant::now() + LISTED;
            let mut seen = false;
            loop {
                match reach().await {
                    // Gone, or it knows nothing of this.
                    None => return,
                    Some(ids) if ids.iter().any(|i| i == id) => seen = true,
                    // The next report has it.
                    Some(_) if (!seen || returned) && Instant::now() < until => {}
                    Some(_) => return,
                }
                tokio::time::sleep(if seen { ASK } else { LOOK.min(ASK) }).await;
            }
        };
        // Beside it, as the server may take long to say nothing.
        let opened = async {
            while self.unwatched().await && crate::fleet::claude::lock::moving_to(session).is_none()
            {
                tokio::time::sleep(LOOK).await;
            }
        };
        tokio::select! {
            () = listed => {}
            () = opened => {}
        }
    }

    /// Resolves when the prompt is open no more.
    async fn until_over(&self) {
        let (mut watch, mut idle) = (Changes::default(), 0);
        loop {
            tokio::time::sleep(LOOK).await;
            let began = Instant::now();
            // It may be between two prompts for a moment.
            idle = match !self.unseen && self.waits().await == Some(false) {
                true => idle + 1,
                false => 0,
            };
            if idle > 1 || (watch.changed(&self.transcript.path) && self.done().await) {
                return;
            }
            // Nothing can be told there any more.
            if began.elapsed() >= READ {
                return;
            }
        }
    }

    /// Whether the session shows the prompt, soon enough.
    async fn shows(&self) -> bool {
        let until = Instant::now() + SHOWS;
        while Instant::now() < until {
            if self.waits().await == Some(true) {
                return true;
            }
            tokio::time::sleep(LOOK.min(Duration::from_millis(200))).await;
        }
        false
    }

    /// What became of an answer that the hook printed.
    async fn confirmed(&self, allow: bool, within: Duration) -> CommandResult {
        let until = Instant::now() + within;
        let mut goes_on: Option<Instant> = None;
        let ok = || CommandResult {
            ok: true,
            ..CommandResult::default()
        };
        while Instant::now() < until {
            let began = Instant::now();
            let rows = self.rows().await.filter(|_| self.before.is_some());
            if let Some(r) = rows.as_ref().filter(|r| r.open == 0 && !r.done.is_empty()) {
                // The owner may have been faster in the session: Claude Code takes theirs then.
                let ours = |d: &peek::CallDone| match allow {
                    true => !d.refused(),
                    false => d.failed && d.text.contains(DENIED),
                };
                // Of two alike, which one is this can't be told.
                return match r.done.iter().filter(|d| ours(d)).count() {
                    _ if allow && !r.lost.is_empty() => CommandResult::err(ANSWER_UNSURE),
                    0 => CommandResult::err(ANSWERED_FIRST),
                    n if n == r.done.len() => ok(),
                    _ => CommandResult::err(ANSWER_UNSURE),
                };
            }
            // Only a look that worked says that there is no refusal.
            let clear = rows
                .is_some_and(|r| r.lost.is_empty() && !r.done.iter().any(peek::CallDone::refused));
            // What runs now has no result yet. A session that went on may have been told so, or no, by
            // the owner there; a No would be in the transcript soon, and leave most sessions idle. One
            // that the session didn't show nobody else could answer, unless that shows it now.
            let on = (self.process().await).is_some_and(|p| !p.waits && (p.busy || self.unseen));
            goes_on = on.then(|| goes_on.unwrap_or_else(Instant::now));
            if allow && clear && goes_on.is_some_and(|at| began >= at + SETTLE) {
                return ok();
            }
            tokio::time::sleep(LOOK.min(Duration::from_millis(200))).await;
        }
        CommandResult::err(ANSWER_UNSURE)
    }
}

/// What Claude Code's process that runs a session says of itself.
#[derive(Clone, Copy, Debug, PartialEq)]
struct Process {
    /// It waits at a permission prompt.
    waits: bool,
    /// It works.
    busy: bool,
    /// Nobody has it open. (It says nothing once somebody has.)
    unwatched: bool,
}

/// Whether the session `runs` with its transcript at `transcript` stands at a permission prompt.
/// `None` when nothing says so.
pub fn at_a_prompt(transcript: &Path, runs: &str) -> Option<bool> {
    // <profile>/projects/<folder>/<session>.jsonl
    let sessions = transcript.ancestors().nth(3)?.join("sessions");
    process(&sessions, runs).map(|p| p.waits)
}

/// Whether nobody has the session open whose transcript is at `transcript`, by the word of the process
/// that runs it. False too where nothing says so.
pub(super) fn nobody_has_open(transcript: &Path) -> bool {
    let its = || {
        let sessions = transcript.ancestors().nth(3)?.join("sessions");
        process(&sessions, transcript.file_stem()?.to_str()?)
    };
    its().is_some_and(|p| p.unwatched)
}

/// The process that runs the session `runs`, by Claude Code's own `sessions/<pid>.json`. Of several,
/// one that waits counts, and one that is open; not one that is gone: a machine that lost its power leaves
/// files behind.
fn process(sessions: &Path, runs: &str) -> Option<Process> {
    let mut seen: Option<Process> = None;
    for file in std::fs::read_dir(sessions).ok()?.flatten() {
        let path = file.path();
        if path.extension().is_none_or(|e| e != "json") {
            continue;
        }
        let pid = path.file_stem().and_then(|s| s.to_str()?.parse().ok());
        if pid.is_some_and(|p| !crate::fleet::peers::entry::pid_alive(p)) {
            continue;
        }
        let read = std::fs::read(path).ok();
        let Some(v) = read.and_then(|b| serde_json::from_slice::<Value>(&b).ok()) else {
            continue;
        };
        let text = |k: &str| v.get(k).and_then(Value::as_str);
        if text("sessionId") == Some(runs) {
            let p = Process {
                waits: text("status") == Some("waiting") && text("waitingFor") == Some(AT_A_PROMPT),
                busy: text("status") == Some("busy"),
                unwatched: v.get("unwatched") == Some(&Value::Bool(true)),
            };
            seen = Some(seen.map_or(p, |q| Process {
                waits: p.waits || q.waits,
                busy: p.busy || q.busy,
                unwatched: p.unwatched && q.unwatched,
            }));
        }
    }
    seen
}

/// Where a subagent's conversation is written, beside its session's.
fn subagent(transcript: &Path, agent: &str) -> Option<PathBuf> {
    let plain = |c: char| c.is_ascii_alphanumeric() || matches!(c, '-' | '_');
    let named = !agent.is_empty() && agent.chars().all(plain);
    named.then(|| {
        let folder = transcript.with_extension("").join("subagents");
        folder.join(format!("agent-{agent}.jsonl"))
    })
}

async fn calls(transcript: &Transcript, tool: &str, input: &Value) -> Option<CallRows> {
    let (t, tool, input) = (transcript.clone(), tool.to_owned(), input.clone());
    in_time(move || t.calls(&tool, &input)).await
}

/// How a file was last written: its length, and when.
type Stamp = (u64, SystemTime);

fn stamp(path: &Path) -> Option<Stamp> {
    let m = std::fs::metadata(path).ok()?;
    Some((m.len(), m.modified().ok()?))
}

/// A conversation, a session's or a subagent's, as it was when the prompt came.
#[derive(Clone, Default)]
struct Transcript {
    path: PathBuf,
    /// The profile's `projects` folder, which `path` is in.
    projects: PathBuf,
    /// Copies in the folders of other projects, as a session leaves one that moves to another machine.
    old: HashMap<PathBuf, Stamp>,
    /// How long it was.
    len: u64,
}

impl Transcript {
    /// The one at `path`, and the ids of the call's results so far: none when it isn't written down
    /// yet, `None` when that couldn't be read.
    async fn of(
        path: PathBuf,
        projects: PathBuf,
        tool: &str,
        input: &Value,
    ) -> (Transcript, Option<HashSet<String>>) {
        let unread = Transcript {
            path,
            projects,
            old: HashMap::new(),
            // Only the end of it, whatever comes.
            len: u64::MAX,
        };
        let (mut t, tool, input) = (unread.clone(), tool.to_owned(), input.clone());
        let look = move || {
            if t.path.exists() {
                let all = t.elsewhere().unwrap_or_default().into_iter();
                let all = all.filter(|p| *p != t.path);
                t.old = all.filter_map(|p| Some((p.clone(), stamp(&p)?))).collect();
            }
            let its = t.places()?;
            t.len = its.first().map_or(Some(0), |p| Some(stamp(p)?.0))?;
            let before = match its.is_empty() {
                true => Some(HashSet::new()),
                false => t.calls(&tool, &input).map(|r| {
                    let done = r.done.into_iter().map(|d| d.id);
                    done.chain(r.lost).collect()
                }),
            };
            Some((t, before))
        };
        in_time(look).await.unwrap_or((unread, None))
    }

    /// Where it is now. Claude Code moves it to the folder of another project when the session enters a
    /// worktree. `None` when that can't be looked up.
    fn places(&self) -> Option<Vec<PathBuf>> {
        if self.path.exists() {
            return Some(vec![self.path.clone()]);
        }
        let mut all = self.elsewhere()?;
        // One that was there before is it only once something wrote to it.
        all.retain(|p| {
            self.old
                .get(p)
                .is_none_or(|was| stamp(p).as_ref() != Some(was))
        });
        Some(all)
    }

    /// The files of its name in the folders of all projects.
    fn elsewhere(&self) -> Option<Vec<PathBuf>> {
        // `<project>/<session>.jsonl`, or further down.
        let its = self.path.strip_prefix(&self.projects).ok()?;
        let its: PathBuf = its.iter().skip(1).collect();
        let all = std::fs::read_dir(&self.projects).ok()?.flatten();
        let there = all.map(|d| d.path().join(&its)).filter(|p| p.exists());
        Some(there.collect())
    }

    fn calls(&self, tool: &str, input: &Value) -> Option<CallRows> {
        match self.places()?.as_slice() {
            [one] => peek::calls(one, tool, input, self.len),
            _ => None,
        }
    }
}

/// What `look` finds, a look at files. `None` when that takes too long.
pub(super) async fn in_time<T: Send + 'static>(
    look: impl FnOnce() -> Option<T> + Send + 'static,
) -> Option<T> {
    let looking = tokio::task::spawn_blocking(look);
    tokio::time::timeout(READ, looking).await.ok()?.ok()?
}

/// What a hook was started for, in a session of the fleet.
pub(super) struct Asked {
    pub session: String,
    /// The profile's folder.
    pub dir: PathBuf,
    /// Its `projects` folder, resolved, as `transcript` is, which is in it.
    pub projects: PathBuf,
    pub transcript: PathBuf,
}

/// Serve one hook whose input is `hook`, until it is answered, let go or `gone`. Whether it was handed
/// an answer. `back`: set for one that comes back when this agent stops, with what it kept from the
/// one before.
pub(super) async fn serve(
    prompts: &Prompts,
    asked: Asked,
    (hook, back): (&Value, Option<Option<Value>>),
    write: &tokio::sync::Mutex<OwnedWriteHalf>,
    read: &mut BufReader<Take<OwnedReadHalf>>,
    (reach, changed): (&Reach, &tokio::sync::Notify),
) -> bool {
    let id = format!("p{}", crate::util::random_hex(8));
    let now = crate::util::now_ms();
    let (Some(mut shown), Some(same)) = (prompt::shown(hook, &id, now), prompt::same(hook)) else {
        return false;
    };
    let Some((tool, input)) = prompt::call(hook) else {
        return false;
    };
    let runs = hook.get("session_id").and_then(Value::as_str);
    let agent = hook.get("agent_id").filter(|a| !a.is_null());
    let transcript = match agent {
        None => asked.transcript,
        Some(a) => {
            let Some(its) = a.as_str().and_then(|a| subagent(&asked.transcript, a)) else {
                return false;
            };
            its
        }
    };
    let comes_back = back.is_some();
    let kept = match back.flatten() {
        None => None,
        Some(v) => match Kept::read(v, &shown.digest, &transcript) {
            None => return false,
            kept => kept,
        },
    };
    let returned = kept.is_some();
    // What the call's results were when the prompt came: by now its own may be among them.
    let (transcript, before) = match kept {
        None => Transcript::of(transcript, asked.projects, tool, input).await,
        Some(k) => {
            (shown.id, shown.asked_at, shown.asked_before) = (k.id, k.asked_at, k.asked_before);
            let projects = asked.projects;
            let t = Transcript {
                path: k.path,
                projects,
                old: k.old,
                len: k.len,
            };
            (t, k.before)
        }
    };
    let id = shown.id.clone();
    let kind = kind(hook, &shown).await;
    let watch = Watch {
        sessions: asked.dir.join("sessions"),
        runs: runs.unwrap_or_default().to_owned(),
        tool: tool.to_owned(),
        input: input.clone(),
        before,
        transcript,
        asked_at: shown.asked_at,
        unseen: agent.is_some(),
    };
    let mut gone = Box::pin(gone(read));
    let holds = async {
        let open = match watch.unseen {
            true => watch.unwatched().await,
            // It showed it before: a prompt that comes up only now is another one.
            false if returned => watch.waits().await == Some(true),
            false => watch.shows().await,
        };
        // It may have been answered while no agent was there, and the session be at another one.
        open && !(returned && watch.any_done().await)
    };
    let holds = tokio::select! {
        yes = holds => yes,
        () = &mut gone => return false,
    };
    // A subagent's prompt that isn't kept comes up in its session. One that came back was counted.
    if (holds || watch.unseen) && !returned {
        prompts.count(&asked.session, kind.as_ref(), None);
    }
    if !holds {
        return false;
    }
    let (give, mut taken) = oneshot::channel();
    let asked_before = prompts.asked(same.clone(), shown.asked_at);
    if !returned {
        shown.asked_before = asked_before;
    }
    // Before anybody can answer it.
    if let Some(word) = Kept::word(&shown, &watch).filter(|_| comes_back) {
        if say(&mut *write.lock().await, &word).await.is_err() {
            return false;
        }
    }
    let held = Held {
        session: asked.session.clone(),
        shown,
        same,
        kind,
        watch: watch.clone(),
        unseen: watch.unseen,
        give: Some(give),
    };
    {
        let mut all = prompts.held();
        // Two hooks can't be beside one prompt.
        if all.contains_key(&id) {
            return false;
        }
        all.insert(id.clone(), held);
    }
    let _held = Release {
        prompts,
        id: &id,
        changed,
    };
    changed.notify_one();
    let session = asked.session;
    match returned {
        true => tracing::info!(%session, "a hook came back beside a permission prompt"),
        false => tracing::debug!(%session, "a hook waits beside a permission prompt"),
    }
    let shown_there = async {
        match watch.unseen {
            true => {
                watch
                    .until_shown_there(&session, &id, reach, returned)
                    .await
            }
            false => std::future::pending().await,
        }
    };
    let answer = tokio::select! {
        biased;
        t = &mut taken => t.ok(),
        () = &mut gone => None,
        () = shown_there => {
            tracing::debug!(%session, "a permission prompt goes to its session; its hook ends");
            None
        }
        () = watch.until_over() => {
            tracing::debug!(%session, "a permission prompt was answered elsewhere; its hook ends");
            None
        }
    };
    let Some((verdict, told)) = answer else {
        return false;
    };
    drop(gone);
    if hand(write, &verdict).await.is_err() {
        return true;
    }
    // It may throw the answer away: this was turned off, or the answer is for another call.
    let mut word = String::new();
    match tokio::time::timeout(WORD, read.read_line(&mut word)).await {
        Ok(Ok(_)) if word == PRINTS => drop(told.send(Heard::Prints)),
        Ok(_) => {}
        Err(_) => drop(told.send(Heard::None)),
    }
    true
}

/// What is counted of the call: it depends on the worktree it is made in.
async fn kind(hook: &Value, shown: &PermissionPrompt) -> Option<Kind> {
    let cwd = PathBuf::from(hook.get("cwd").and_then(Value::as_str)?);
    let top = {
        let cwd = cwd.clone();
        let has_git = |d: &&Path| d.join(".git").symlink_metadata().is_ok();
        in_time(move || cwd.ancestors().find(has_git).map(Path::to_owned)).await
    };
    prompt_kind::of(hook, shown, &top.unwrap_or(cwd))
}

/// The hook goes on hearing that this agent is there until it has said its word.
async fn hand(write: &tokio::sync::Mutex<OwnedWriteHalf>, verdict: &Verdict) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(verdict)?;
    line.push(b'\n');
    write.lock().await.write_all(&line).await?;
    Ok(())
}

/// Takes the hook off the list when it is done with, however that ends.
struct Release<'a> {
    prompts: &'a Prompts,
    id: &'a str,
    changed: &'a tokio::sync::Notify,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        self.prompts.held().remove(self.id);
        self.changed.notify_one();
    }
}

#[cfg(test)]
mod tests {
    use super::super::dialogs::{listen, socket, Serves};
    use super::super::profiles::{fake::FakeProfiles, ProfileSet};
    use super::*;
    use crate::fleet::claude::lock;
    use serde_json::json;
    use std::io::Write;
    use tokio::io::AsyncReadExt;
    use tokio::net::UnixStream;
    use tokio::sync::Notify;

    /// What the made-up fleet server says when it is asked for the prompts it lists.
    #[derive(Clone, Copy, PartialEq)]
    enum Server {
        /// All that the agent would report.
        Lists,
        /// It has no report with them.
        Behind,
        Gone,
        /// It never answers.
        Hangs,
    }

    /// An agent's listener over a made-up profile with one session.
    struct Rig {
        f: FakeProfiles,
        sid: String,
        fleet: PathBuf,
        profiles: Arc<ProfileSet>,
        transcript: PathBuf,
        server: Arc<Mutex<Server>>,
        listener: tokio::task::JoinHandle<()>,
    }

    impl Drop for Rig {
        fn drop(&mut self) {
            self.listener.abort();
            lock::clear_moving(&self.sid);
        }
    }

    const AGENT: &str = "a5f0d2814a92c335a";

    fn own_file() -> String {
        format!("{}.json", std::process::id())
    }

    impl Rig {
        async fn new() -> Rig {
            let f = FakeProfiles::new(&["a", "b"]);
            // Moves are marked for the whole process, so each test has a session of its own.
            let sid = format!("aaaaaaaa-0000-4000-8000-{}", crate::util::random_hex(6));
            let dir = f.dir(1);
            let job = dir.join("jobs/job1");
            std::fs::create_dir_all(&job).unwrap();
            std::fs::create_dir_all(dir.join("sessions")).unwrap();
            let state = json!({"sessionId": sid, "state": "working"});
            std::fs::write(job.join("state.json"), state.to_string()).unwrap();
            let transcript = dir.join(format!("projects/-w-shop/{sid}.jsonl"));
            let agents = transcript.with_extension("").join("subagents");
            std::fs::create_dir_all(agents).unwrap();
            std::fs::write(&transcript, "").unwrap();
            std::fs::write(super::subagent(&transcript, AGENT).unwrap(), "").unwrap();
            let profiles = Arc::new(f.set());
            let fleet = f.root().join("private/fleet");
            let server = Arc::new(Mutex::new(Server::Lists));
            let listener = Rig::listens(&profiles, &fleet, &server);
            let rig = Rig {
                f,
                sid,
                fleet,
                profiles,
                transcript,
                server,
                listener,
            };
            rig.status("busy", true);
            until(|| rig.profiles.dialogs().listening()).await;
            rig
        }

        fn listens(
            profiles: &Arc<ProfileSet>,
            fleet: &Path,
            server: &Arc<Mutex<Server>>,
        ) -> tokio::task::JoinHandle<()> {
            let reach: Reach = {
                let (server, prompts) = (server.clone(), profiles.prompts().clone());
                Arc::new(move || {
                    let now = *server.lock().unwrap();
                    let ids = prompts.of(&|_| true).into_iter().map(|p| p.id).collect();
                    Box::pin(async move {
                        match now {
                            Server::Lists => Some(ids),
                            Server::Behind => Some(Vec::new()),
                            Server::Gone => None,
                            Server::Hangs => std::future::pending().await,
                        }
                    })
                })
            };
            let on = Serves {
                dialogs: false,
                prompts: Some(reach),
            };
            let changed = Arc::new(Notify::new());
            tokio::spawn(listen(profiles.clone(), fleet.to_owned(), on, changed))
        }

        /// The agent stops, and `then` another one is there, which knows nothing.
        async fn restarts(&mut self, then: impl FnOnce(&Rig)) {
            self.listener.abort();
            let _ = (&mut self.listener).await;
            then(self);
            self.profiles = Arc::new(self.f.set());
            self.listener = Rig::listens(&self.profiles, &self.fleet, &self.server);
            until(|| self.profiles.dialogs().listening()).await;
        }

        /// A hook that comes back when the agent stops, with what it `kept`.
        async fn again(&self, input: &Value, kept: Option<&Value>) -> UnixStream {
            let mut c = UnixStream::connect(socket(&self.fleet)).await.unwrap();
            let mut hello = json!({"hook": input, "says": true, "again": true});
            if let Some(k) = kept {
                hello["kept"] = k.clone();
            }
            c.write_all(format!("{hello}\n").as_bytes()).await.unwrap();
            c
        }

        /// [`Rig::again`], once it is kept: what it is to keep, and what a view is shown of it.
        async fn keeps(
            &self,
            input: &Value,
            kept: Option<&Value>,
        ) -> (UnixStream, Value, PermissionPrompt) {
            let (word, c) = handed(self.again(input, kept).await).await;
            let word: Value = serde_json::from_str(&word).unwrap();
            until(|| !self.list().is_empty()).await;
            (c, word["kept"].clone(), self.list().remove(0))
        }

        /// What Claude Code's process says of the session: this one, as it has to run.
        fn status(&self, status: &str, unwatched: bool) {
            let pid = std::process::id();
            let mut v = json!({"pid": pid, "sessionId": self.sid, "status": status});
            if status == "waiting" {
                v["waitingFor"] = json!("permission prompt");
            }
            if unwatched {
                v["unwatched"] = json!(true);
            }
            let dir = self.f.dir(1).join("sessions");
            // As a whole, as Claude Code does.
            std::fs::write(dir.join("own.tmp"), v.to_string()).unwrap();
            std::fs::rename(dir.join("own.tmp"), dir.join(own_file())).unwrap();
        }

        fn server(&self, s: Server) {
            *self.server.lock().unwrap() = s;
        }

        fn input(&self, command: &str, subagent: bool) -> Value {
            let mut v = json!({"session_id": self.sid, "transcript_path": self.transcript,
                "cwd": "/w/shop", "permission_mode": "auto",
                "hook_event_name": "PermissionRequest", "tool_name": "Bash",
                "tool_input": {"command": command}});
            if subagent {
                v["agent_id"] = json!(AGENT);
                v["agent_type"] = json!("general-purpose");
            }
            v
        }

        /// The call and, if it is over, its result.
        fn ran(&self, command: &str, id: &str, subagent: bool, result: Option<(bool, &str)>) {
            let path = match subagent {
                true => super::subagent(&self.transcript, AGENT).unwrap(),
                false => self.transcript.clone(),
            };
            let mut f = std::fs::File::options()
                .create(true)
                .append(true)
                .open(path)
                .unwrap();
            let call = json!({"type": "assistant", "message": {"content": [{"type": "tool_use",
                "id": id, "name": "Bash", "input": {"command": command}}]}});
            writeln!(f, "{call}").unwrap();
            if let Some((failed, text)) = result {
                let at = time::OffsetDateTime::now_utc();
                let at = at.format(&time::format_description::well_known::Rfc3339);
                let r = json!({"type": "user", "timestamp": at.unwrap(),
                    "message": {"content": [{"type": "tool_result", "tool_use_id": id,
                        "is_error": failed, "content": text}]}});
                writeln!(f, "{r}").unwrap();
            }
        }

        async fn hook(&self, input: &Value) -> UnixStream {
            let mut c = UnixStream::connect(socket(&self.fleet)).await.unwrap();
            let line = format!("{}\n", json!({"hook": input, "says": true}));
            c.write_all(line.as_bytes()).await.unwrap();
            c
        }

        /// A hook that is kept, with what a view is shown of it.
        async fn waiting(&self, subagent: bool) -> (UnixStream, PermissionPrompt) {
            let c = self.hook(&self.input("git push", subagent)).await;
            until(|| !self.list().is_empty()).await;
            (c, self.list().remove(0))
        }

        fn list(&self) -> Vec<PermissionPrompt> {
            self.profiles.prompts().list(&self.sid)
        }

        fn reported(&self) -> SessionInfo {
            let mut all = [SessionInfo {
                session_id: self.sid.clone(),
                state: SessionState::Working,
                status: Some(SessionStatus::Busy),
                ..SessionInfo::default()
            }];
            self.profiles.prompts().mark(&mut all);
            all[0].clone()
        }

        async fn answer(&self, p: &PermissionPrompt, allow: bool) -> CommandResult {
            let prompts = self.profiles.prompts();
            let verdict = verdict(allow, &p.digest);
            prompts.answer(&self.sid, &p.id, verdict).await
        }
    }

    async fn until(f: impl Fn() -> bool) {
        let end = Instant::now() + Duration::from_secs(20);
        while !f() {
            assert!(Instant::now() < end, "never came");
            tokio::time::sleep(Duration::from_millis(5)).await;
        }
    }

    fn verdict(allow: bool, digest: &str) -> Verdict {
        Verdict {
            allow,
            digest: digest.to_owned(),
            words: None,
        }
    }

    /// The answer that the agent hands over before it lets the hook go, if any. The hook uses it.
    async fn heard(c: UnixStream) -> String {
        let (answer, mut c) = handed(c).await;
        if !answer.is_empty() {
            c.write_all(PRINTS.as_bytes()).await.unwrap();
        }
        answer
    }

    /// The same, with the hook's word still to be said.
    async fn handed(mut c: UnixStream) -> (String, UnixStream) {
        let mut answer = String::new();
        let read = async {
            // It takes no more than its line: what follows is for the next look.
            let mut from = BufReader::with_capacity(1, &mut c);
            // An empty line is the agent's word that it is still at it.
            while answer.trim().is_empty() {
                answer.clear();
                if !from.read_line(&mut answer).await.is_ok_and(|n| n > 0) {
                    answer.clear();
                    return;
                }
            }
        };
        let read = tokio::time::timeout(Duration::from_secs(20), read);
        read.await.expect("let go");
        (answer, c)
    }

    #[tokio::test]
    async fn a_prompt_and_its_owners_answer_are_counted_without_its_values() {
        let command = "make check --only hunter2";
        for (unseen, allow) in [(false, true), (false, false), (true, true)] {
            let rig = Rig::new().await;
            let (to, mut counted) = mpsc::channel(9);
            rig.profiles.prompts().count_to(to);
            rig.status(if unseen { "busy" } else { "waiting" }, true);
            let c = rig.hook(&rig.input(command, unseen)).await;
            until(|| !rig.list().is_empty()).await;
            let p = rig.list().remove(0);
            let session = async {
                heard(c).await;
                let said = if allow { "ok" } else { DENIED };
                rig.ran(command, "t1", unseen, Some((!allow, said)));
                rig.status("busy", true);
            };
            let (r, ()) = tokio::join!(rig.answer(&p, allow), session);
            assert_eq!(error(&r), "none");
            let mut all = Vec::new();
            while let Ok(c) = counted.try_recv() {
                assert_eq!(c.session_id, rig.sid);
                assert_eq!(c.kind.words, ["make", "check", "--only", "[value]"]);
                all.push(c.allowed);
            }
            assert_eq!(all, [None, Some(allow)], "unseen: {unseen}");
        }
    }

    /// One that nobody was asked isn't counted; one that goes to its session is, with no answer.
    #[tokio::test]
    async fn only_a_prompt_that_comes_up_is_counted() {
        for (subagent, unwatched, want) in [(false, true, 0), (true, false, 1)] {
            let rig = Rig::new().await;
            let (to, mut counted) = mpsc::channel(9);
            rig.profiles.prompts().count_to(to);
            // The session never stands at a prompt, or somebody has it open.
            rig.status("busy", unwatched);
            let c = rig.hook(&rig.input("make check", subagent)).await;
            assert_eq!(heard(c).await, "");
            let mut n = 0;
            while let Ok(c) = counted.try_recv() {
                assert_eq!(c.allowed, None);
                n += 1;
            }
            assert_eq!(n, want, "subagent: {subagent}");
        }
    }

    /// The hook looks once more whether this is on and the answer is for its call. When it doesn't use
    /// it, nothing was allowed, whatever the session does next.
    #[tokio::test]
    async fn an_answer_that_the_hook_throws_away_is_never_said_to_be_taken() {
        for unseen in [false, true] {
            for (word, want) in [
                (None, NO_HOOK),
                (Some("no\n"), NO_HOOK),
                (Some("prints"), NO_HOOK),
                (Some(PRINTS), "none"),
            ] {
                let rig = Rig::new().await;
                rig.status("waiting", true);
                let (c, p) = rig.waiting(unseen).await;
                let session = async {
                    let (answer, mut c) = handed(c).await;
                    assert!(answer.contains("\"allow\":true"));
                    // It goes on, as after a yes in the session.
                    rig.status("busy", true);
                    if let Some(w) = word {
                        c.write_all(w.as_bytes()).await.unwrap();
                    }
                };
                let (r, ()) = tokio::join!(rig.answer(&p, true), session);
                assert_eq!(error(&r), want, "unseen: {unseen}, {word:?}");
            }
        }
        // One that hangs says neither, and the session going on doesn't tell why it does.
        for goes_on in [false, true] {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (c, p) = rig.waiting(false).await;
            let session = async {
                let c = handed(c).await;
                if goes_on {
                    rig.status("busy", true);
                }
                c
            };
            let (r, _c) = tokio::join!(rig.answer(&p, true), session);
            assert_eq!(error(&r), ANSWER_UNSURE);
            until(|| rig.list().is_empty()).await;
        }
    }

    /// An older pooltime's: whether it used an answer couldn't be told.
    #[tokio::test]
    async fn a_hook_that_wont_say_whether_it_prints_is_let_go_at_once() {
        let rig = Rig::new().await;
        for subagent in [false, true] {
            rig.status(if subagent { "busy" } else { "waiting" }, true);
            for more in [json!({}), json!({"says": false})] {
                let mut line = json!({"hook": rig.input("git push", subagent)});
                line.as_object_mut()
                    .unwrap()
                    .extend(more.as_object().unwrap().clone());
                let mut c = UnixStream::connect(socket(&rig.fleet)).await.unwrap();
                c.write_all(format!("{line}\n").as_bytes()).await.unwrap();
                let mut word = [0; 1];
                let read = tokio::time::timeout(Duration::from_secs(20), c.read(&mut word)).await;
                assert_eq!(read.expect("let go").unwrap(), 0);
            }
        }
        assert!(rig.list().is_empty());
    }

    /// The owner says no at the terminal in the same moment. Claude Code takes the first of the two.
    #[tokio::test]
    async fn a_no_in_the_session_right_then_is_never_said_to_be_an_allow() {
        let no = "The user doesn't want to proceed with this tool use.";
        for (status, row, want) in [
            // Its row comes a little after the session went on, or it only stops.
            ("busy", Some((true, no)), ANSWERED_FIRST),
            ("idle", Some((true, no)), ANSWERED_FIRST),
            ("idle", None, ANSWER_UNSURE),
            ("shell", None, ANSWER_UNSURE),
            ("busy", Some((false, "ok")), "none"),
            ("busy", None, "none"),
        ] {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (_c, _) = rig.waiting(false).await;
            let watch = {
                let held = rig.profiles.prompts().held();
                held.values().next().unwrap().watch.clone()
            };
            let session = async {
                rig.status(status, true);
                if let Some(result) = row {
                    tokio::time::sleep(SETTLE / 2).await;
                    rig.ran("git push", "t1", false, Some(result));
                }
            };
            let (r, ()) = tokio::join!(watch.confirmed(true, SETTLE * 8), session);
            assert_eq!(error(&r), want, "{status} {row:?}");
        }
    }

    /// What wasn't read doesn't say that there is no refusal.
    #[tokio::test]
    async fn an_allow_is_never_said_to_be_taken_without_a_look_at_the_transcript() {
        let no = Some((true, "The user doesn't want to proceed with this tool use."));
        let ok = Some((false, "ok"));
        type Then = fn(&Rig) -> Option<Stuck>;
        let gone: Then = |r| {
            std::fs::remove_file(&r.transcript).unwrap();
            None
        };
        let hangs: Then = |r| Some(Stuck::at(r.transcript.clone()));
        // Which of the two folders it is in can't be told.
        let twice: Then = |r| {
            for p in ["-w-one", "-w-two"] {
                let dir = r.f.dir(1).join("projects").join(p);
                std::fs::create_dir_all(&dir).unwrap();
                std::fs::write(dir.join(r.transcript.file_name().unwrap()), "").unwrap();
            }
            std::fs::remove_file(&r.transcript).unwrap();
            None
        };
        let there: Then = |_| None;
        for (what, then, rows, want) in [
            ("gone", gone, vec![], ANSWER_UNSURE),
            ("hangs", hangs, vec![], ANSWER_UNSURE),
            ("in two folders", twice, vec![], ANSWER_UNSURE),
            // The same call twice, side by side.
            (
                "no, one open",
                there,
                vec![("t1", no), ("t2", None)],
                ANSWER_UNSURE,
            ),
            (
                "no and yes",
                there,
                vec![("t1", no), ("t2", ok)],
                ANSWER_UNSURE,
            ),
            (
                "yes and no",
                there,
                vec![("t1", ok), ("t2", no)],
                ANSWER_UNSURE,
            ),
            (
                "no and no",
                there,
                vec![("t1", no), ("t2", no)],
                ANSWERED_FIRST,
            ),
            ("yes and yes", there, vec![("t1", ok), ("t2", ok)], "none"),
            (
                "yes, one open",
                there,
                vec![("t1", ok), ("t2", None)],
                "none",
            ),
            ("nothing yet", there, vec![], "none"),
        ] {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (_c, _) = rig.waiting(false).await;
            let watch = {
                let held = rig.profiles.prompts().held();
                held.values().next().unwrap().watch.clone()
            };
            let _stuck = then(&rig);
            for (id, result) in rows {
                rig.ran("git push", id, false, result);
            }
            rig.status("busy", true);
            let r = watch.confirmed(true, SETTLE * 8).await;
            assert_eq!(error(&r), want, "{what}");
        }
    }

    #[tokio::test]
    async fn a_conversation_that_isnt_written_down_yet_has_nothing_before() {
        let rig = Rig::new().await;
        let input = json!({"command": "git push"});
        let at = rig.transcript.clone();
        let of = async || {
            let projects = rig.f.dir(1).join("projects");
            let (_, before) = Transcript::of(at.clone(), projects, "Bash", &input).await;
            before.map(|b| b.len())
        };
        assert_eq!(of().await, Some(0));
        rig.ran("git push", "t0", false, Some((false, "ok")));
        assert_eq!(of().await, Some(1));
        std::fs::remove_file(&at).unwrap();
        assert_eq!(of().await, Some(0));
        let _stuck = Stuck::at(at.clone());
        assert_eq!(of().await, None);
    }

    /// Then a result from long ago could be taken for this one's.
    #[tokio::test]
    async fn nothing_is_sure_where_what_was_before_could_not_be_read() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        rig.ran("git push", "t0", false, Some((false, "ok")));
        let (_c, _) = rig.waiting(false).await;
        let mut watch = {
            let held = rig.profiles.prompts().held();
            held.values().next().unwrap().watch.clone()
        };
        watch.before = None;
        rig.status("busy", true);
        for allow in [true, false] {
            let r = watch.confirmed(allow, SETTLE * 4).await;
            assert_eq!(error(&r), ANSWER_UNSURE);
        }
    }

    /// As when it enters a worktree. The turn may be over right after.
    #[tokio::test]
    async fn a_conversation_that_moves_to_another_folder_is_followed() {
        for (subagent, failed, want) in [
            (false, None, ANSWER_UNSURE),
            (false, Some((false, "ok")), "none"),
            (
                false,
                Some((true, "The user doesn't want to proceed")),
                ANSWERED_FIRST,
            ),
            (true, Some((false, "ok")), "none"),
        ] {
            let mut rig = Rig::new().await;
            rig.status(if subagent { "busy" } else { "waiting" }, true);
            rig.ran("git push", "t0", subagent, Some((false, "ok")));
            let (_c, _) = rig.waiting(subagent).await;
            let watch = {
                let held = rig.profiles.prompts().held();
                held.values().next().unwrap().watch.clone()
            };
            let to = rig.f.dir(1).join("projects/-w-shop-two");
            let from = rig.transcript.parent().unwrap().to_owned();
            std::fs::rename(from, &to).unwrap();
            rig.transcript = to.join(rig.transcript.file_name().unwrap());
            if let Some(result) = failed {
                rig.ran("git push", "t1", subagent, Some(result));
            }
            rig.status(if subagent { "busy" } else { "idle" }, true);
            let r = watch.confirmed(true, SETTLE * 8).await;
            assert_eq!(error(&r), want, "subagent: {subagent}, {failed:?}");
        }
    }

    impl Rig {
        fn watch(&self) -> Watch {
            let held = self.profiles.prompts().held();
            held.values().next().unwrap().watch.clone()
        }

        /// Its conversation goes to the folder of another project, over what is there.
        fn moves(&mut self, to: &str) {
            let to = self.f.dir(1).join("projects").join(to);
            std::fs::create_dir_all(&to).unwrap();
            let to = to.join(self.transcript.file_name().unwrap());
            std::fs::rename(&self.transcript, &to).unwrap();
            self.transcript = to;
        }
    }

    /// A session that moved to another machine and back, into another folder, left one here.
    #[tokio::test]
    async fn an_old_copy_of_a_conversation_is_not_taken_for_the_one_that_moved() {
        let no = "The user doesn't want to proceed with this tool use.";
        // It may go to where the old one is, as when it leaves its worktree.
        for to in ["-w-shop-two", "-w-old"] {
            for (result, want) in [((false, "ok"), "none"), ((true, no), ANSWERED_FIRST)] {
                let mut rig = Rig::new().await;
                let old = rig.f.dir(1).join("projects/-w-old");
                std::fs::create_dir_all(&old).unwrap();
                let old = old.join(rig.transcript.file_name().unwrap());
                std::fs::write(&old, "").unwrap();
                rig.status("waiting", true);
                let (_c, _) = rig.waiting(false).await;
                let watch = rig.watch();
                rig.moves(to);
                rig.ran("git push", "t1", false, Some(result));
                rig.status("idle", true);
                let r = watch.confirmed(true, SETTLE * 8).await;
                assert_eq!(error(&r), want, "{to} {result:?}");
            }
        }
        // Only the old one is left: it says nothing of this call.
        let rig = Rig::new().await;
        let old = rig.f.dir(1).join("projects/-w-old");
        std::fs::create_dir_all(&old).unwrap();
        std::fs::write(old.join(rig.transcript.file_name().unwrap()), "").unwrap();
        rig.status("waiting", true);
        let (_c, _) = rig.waiting(false).await;
        let watch = rig.watch();
        std::fs::remove_file(&rig.transcript).unwrap();
        rig.status("busy", true);
        let r = watch.confirmed(true, SETTLE * 4).await;
        assert_eq!(error(&r), ANSWER_UNSURE);
    }

    #[tokio::test]
    async fn a_conversation_is_followed_where_the_projects_folder_is_a_link() {
        let mut rig = Rig::new().await;
        let projects = rig.f.dir(1).join("projects");
        // Within another folder of that name, with one like it.
        let real = rig.f.root().join("projects/kept/of-b");
        std::fs::create_dir_all(real.parent().unwrap()).unwrap();
        std::fs::rename(&projects, &real).unwrap();
        std::os::unix::fs::symlink(&real, &projects).unwrap();
        rig.status("waiting", true);
        let (_c, _) = rig.waiting(false).await;
        let watch = rig.watch();
        rig.moves("-w-shop-two");
        rig.ran("git push", "t1", false, Some((false, "ok")));
        rig.status("idle", true);
        let r = watch.confirmed(true, SETTLE * 8).await;
        assert_eq!(error(&r), "none");
    }

    /// The same call from before says nothing of this one, also where it couldn't be read then.
    #[tokio::test]
    async fn an_old_result_is_no_answer_where_what_was_before_could_not_be_read() {
        let rig = Rig::new().await;
        rig.ran("git push", "t0", false, Some((false, "ok")));
        tokio::time::sleep(Duration::from_millis(5)).await;
        rig.status("waiting", true);
        let (_c, _) = rig.waiting(false).await;
        let mut watch = rig.watch();
        watch.before = None;
        assert!(!watch.over().await, "it still stands");
        rig.ran("git push", "t1", false, Some((false, "ok")));
        assert!(watch.over().await, "answered, and the next prompt is there");
        // One that doesn't say when it was could be this one's.
        let text = std::fs::read_to_string(&rig.transcript).unwrap();
        let text = text.replace("\"timestamp\"", "\"when\"");
        std::fs::write(&rig.transcript, text).unwrap();
        assert!(watch.over().await);
    }

    #[tokio::test]
    async fn a_no_is_seen_however_much_was_written_after_it() {
        let no = "The user doesn't want to proceed with this tool use.";
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (_c, _) = rig.waiting(false).await;
        let watch = rig.watch();
        rig.ran("git push", "t1", false, Some((true, no)));
        rig.ran(
            "cat big",
            "t2",
            false,
            Some((false, &"x".repeat(3_000_000))),
        );
        rig.status("busy", true);
        let r = watch.confirmed(true, SETTLE * 8).await;
        assert_eq!(error(&r), ANSWERED_FIRST);
    }

    /// Its call may be further back than what is read: the result of one beside it was long.
    #[tokio::test]
    async fn a_no_to_a_call_that_is_not_read_is_never_said_to_be_an_allow() {
        let no = "The user doesn't want to proceed with this tool use.";
        // One from before says nothing.
        for (old, again, want) in [
            (false, false, ANSWER_UNSURE),
            // The same call once more, which ran.
            (false, true, ANSWER_UNSURE),
            (true, false, "none"),
            (true, true, "none"),
        ] {
            let rig = Rig::new().await;
            rig.ran("git push", "t1", false, None);
            rig.ran(
                "cat big",
                "t2",
                false,
                Some((false, &"x".repeat(3_000_000))),
            );
            let refused = || {
                let mut f = std::fs::File::options();
                let mut f = f.append(true).open(&rig.transcript).unwrap();
                let r = json!({"type": "user", "message": {"content": [{"type": "tool_result",
                    "tool_use_id": "t1", "is_error": true, "content": no}]}});
                writeln!(f, "{r}").unwrap();
            };
            if old {
                refused();
            }
            rig.status("waiting", true);
            let (_c, _) = rig.waiting(false).await;
            let watch = rig.watch();
            if !old {
                refused();
            }
            if again {
                rig.ran("git push", "t3", false, Some((false, "ok")));
            }
            rig.status("busy", true);
            let r = watch.confirmed(true, SETTLE * 8).await;
            assert_eq!(error(&r), want, "old: {old}, again: {again}");
        }
    }

    /// Its prompt comes up in the session only a moment after the hook is done.
    #[tokio::test]
    async fn a_subagents_allow_is_taken_only_once_its_prompt_stays_away() {
        for (status, want) in [
            ("waiting", ANSWER_UNSURE),
            ("busy", "none"),
            ("idle", "none"),
        ] {
            let rig = Rig::new().await;
            let (_c, _) = rig.waiting(true).await;
            let watch = {
                let held = rig.profiles.prompts().held();
                held.values().next().unwrap().watch.clone()
            };
            let session = async {
                tokio::time::sleep(SETTLE / 2).await;
                rig.status(status, true);
            };
            let (r, ()) = tokio::join!(watch.confirmed(true, SETTLE * 8), session);
            assert_eq!(error(&r), want, "{status}");
        }
    }

    #[tokio::test]
    async fn the_owners_words_go_with_a_no() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (c, p) = rig.waiting(false).await;
        let mut no = verdict(false, &p.digest);
        no.words = Some("not on\nmain".into());
        let session = async {
            let said: Verdict = serde_json::from_str(&heard(c).await).unwrap();
            let out = prompt::output(&rig.input("git push", false), &said).unwrap();
            let told = &out["hookSpecificOutput"]["decision"]["message"];
            let told = told.as_str().unwrap();
            assert_eq!(told, format!("{DENIED} They said: not on\nmain"));
            rig.ran("git push", "t1", false, Some((true, told)));
        };
        let prompts = rig.profiles.prompts();
        let (r, ()) = tokio::join!(prompts.answer(&rig.sid, &p.id, no), session);
        assert!(r.ok, "{r:?}");
    }

    #[tokio::test]
    async fn a_call_that_was_asked_before_says_so() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let mut before = None;
        for (n, allow) in [(0, false), (1, true), (2, false), (3, false)] {
            let (c, p) = rig.waiting(false).await;
            let asked = p.asked_before;
            assert_eq!(asked.map_or(0, |a| a.times), n);
            assert_eq!(asked.and_then(|a| a.allowed_at).is_some(), n >= 2, "{n}");
            assert!(n < 3 || asked.and_then(|a| a.allowed_at) == before);
            before = asked.and_then(|a| a.allowed_at);
            let session = async {
                heard(c).await;
                let text = if allow { "ok" } else { DENIED };
                rig.ran("git push", &format!("t{n}"), false, Some((!allow, text)));
            };
            let (r, ()) = tokio::join!(rig.answer(&p, allow), session);
            assert!(r.ok, "{r:?}");
            until(|| rig.list().is_empty()).await;
        }
        // An Allow that came second allowed nothing.
        let other = Rig::new().await;
        other.status("waiting", true);
        for n in [0, 1] {
            let (c, p) = other.waiting(false).await;
            let allowed = p.asked_before.map(|a| (a.times, a.allowed_at));
            assert_eq!(allowed, (n > 0).then_some((1, None)));
            let session = async {
                heard(c).await;
                let no = "The user doesn't want to proceed with this tool use.";
                other.ran("git push", &format!("t{n}"), false, Some((true, no)));
            };
            let (r, ()) = tokio::join!(other.answer(&p, true), session);
            assert_eq!(error(&r), ANSWERED_FIRST);
            until(|| other.list().is_empty()).await;
        }
        // Another call, another folder, another session.
        let _c = rig.hook(&rig.input("git pull", false)).await;
        until(|| !rig.list().is_empty()).await;
        assert_eq!(rig.list()[0].asked_before, None);
        let same = |k: &str, v: &str| {
            let mut i = rig.input("git push", false);
            i[k] = json!(v);
            prompt::same(&i).unwrap()
        };
        let own = same("prompt_id", "u2");
        assert_eq!(own, same("agent_id", "a1"));
        assert!(own != same("cwd", "/w/other") && own != same("session_id", "x"));

        // Not for long, and not without end.
        let p = Prompts::default();
        let of = |same: &str, now| p.asked(same.into(), now).map(|a| a.times);
        assert_eq!((of("a", 1000), of("a", 1000 + BEFORE - 1)), (None, Some(1)));
        assert_eq!(of("a", 1000 + BEFORE), Some(1), "the first is too long ago");
        for i in 0..MAX_LATELY * 2 {
            p.asked(format!("b{i}"), 1000 + BEFORE);
        }
        assert_eq!(p.lately().len(), MAX_LATELY);
    }

    fn error(r: &CommandResult) -> &str {
        r.error.as_deref().unwrap_or("none")
    }

    const LET_GO: &str = "\"let_go\"\n";

    /// It is the same prompt, for views too, and takes one answer.
    #[tokio::test]
    async fn a_prompt_that_is_open_while_the_agent_restarts_is_answered_after_it() {
        for subagent in [false, true] {
            for allow in [true, false] {
                let mut rig = Rig::new().await;
                let shown = if subagent { "busy" } else { "waiting" };
                rig.status(shown, true);
                // The same call before: its result is not this one's, after a restart too.
                rig.ran("git push", "t0", subagent, Some((false, "done")));
                let input = rig.input("git push", subagent);
                let (mut c, kept, before) = rig.keeps(&input, None).await;
                for _ in 0..2 {
                    rig.restarts(|_| ()).await;
                    assert_eq!(rig.list(), [], "it knows of none");
                    assert_eq!(handed(c).await.0, "", "cut off, and not let go");
                    let (next, again, p) = rig.keeps(&input, Some(&kept)).await;
                    assert_eq!((&again, &p), (&kept, &before));
                    c = next;
                }
                tokio::time::sleep(ASK * 5).await;
                let session = async {
                    let said: Verdict = serde_json::from_str(&heard(c).await).unwrap();
                    assert_eq!((said.allow, &said.digest), (allow, &before.digest));
                    let end = if allow { "done" } else { DENIED };
                    rig.ran("git push", "t1", subagent, Some((!allow, end)));
                    rig.status("busy", true);
                };
                let (r, ()) = tokio::join!(rig.answer(&before, allow), session);
                assert!(r.ok, "{subagent} {allow}: {r:?}");
                until(|| rig.list().is_empty()).await;
                assert_eq!(error(&rig.answer(&before, allow).await), MOVED_ON, "once");
            }
        }
    }

    /// A machine that lost its power keeps the files of the processes it ran: they say nothing of a session
    /// that was resumed since.
    #[test]
    fn what_a_process_that_is_gone_left_says_nothing_of_the_session() {
        let d = tempfile::tempdir().unwrap();
        let mut ended = std::process::Command::new("true").spawn().unwrap();
        ended.wait().unwrap();
        let says = |pid: u32, v: Value| {
            std::fs::write(d.path().join(format!("{pid}.json")), v.to_string()).unwrap();
        };
        let prompt = json!({"sessionId": "s", "status": "waiting", "waitingFor": AT_A_PROMPT});
        says(ended.id(), prompt.clone());
        assert!(process(d.path(), "s").is_none());
        says(
            std::process::id(),
            json!({"sessionId": "s", "status": "busy", "unwatched": true}),
        );
        let p = process(d.path(), "s").unwrap();
        assert!(!p.waits && p.busy && p.unwatched);
        says(std::process::id(), prompt);
        assert!(process(d.path(), "s").unwrap().waits);
    }

    /// While no agent was there. In a session that stands at a prompt again, it is another one.
    #[tokio::test]
    async fn a_hook_that_comes_back_is_let_go_where_its_prompt_may_be_over() {
        type Event = fn(&Rig);
        let events: [(&str, bool, Event); 7] = [
            ("the session went on", false, |r| r.status("busy", true)),
            ("allowed there, and at the next prompt", false, |r| {
                r.ran("git push", "t1", false, Some((false, "done")));
            }),
            ("refused there, and asked again", false, |r| {
                r.ran("git push", "t1", false, Some((true, "refused")));
                r.ran("git push", "t2", false, None);
            }),
            ("its session is gone", false, |r| {
                std::fs::remove_file(r.f.dir(1).join("sessions").join(own_file())).unwrap();
            }),
            ("a subagent's is over", true, |r| {
                r.ran("git push", "t1", true, Some((true, "stopped")));
            }),
            ("somebody opened its session", true, |r| {
                r.status("busy", false)
            }),
            ("the server is gone", true, |r| r.server(Server::Gone)),
        ];
        for (what, subagent, happens) in events {
            let mut rig = Rig::new().await;
            rig.status(if subagent { "busy" } else { "waiting" }, true);
            let input = rig.input("git push", subagent);
            let (_c, kept, p) = rig.keeps(&input, None).await;
            rig.restarts(happens).await;
            let c = rig.again(&input, Some(&kept)).await;
            let (mut word, c) = handed(c).await;
            if word.contains("kept") {
                word = handed(c).await.0;
            }
            assert_eq!(word, LET_GO, "{what}");
            assert_eq!(rig.list(), [], "{what}");
            assert_eq!(error(&rig.answer(&p, true).await), MOVED_ON, "{what}");
        }
    }

    /// The server goes by the report of the agent before, then by one from before the hook was back.
    #[tokio::test]
    async fn a_hidden_prompt_that_came_back_stays_until_the_server_has_the_new_report() {
        let mut rig = Rig::new().await;
        let input = rig.input("git push", true);
        let (_c, kept, p) = rig.keeps(&input, None).await;
        rig.restarts(|_| ()).await;
        let (c, _, _) = rig.keeps(&input, Some(&kept)).await;
        tokio::time::sleep(ASK * 3).await;
        rig.server(Server::Behind);
        tokio::time::sleep(ASK * 5).await;
        assert_eq!(rig.list(), std::slice::from_ref(&p));
        rig.server(Server::Lists);
        tokio::time::sleep(LISTED).await;
        assert_eq!(rig.list(), [p]);
        rig.server(Server::Behind);
        assert_eq!(handed(c).await.0, LET_GO, "it lost it");
    }

    #[tokio::test]
    async fn what_a_hook_kept_of_another_prompt_is_not_used() {
        let mut rig = Rig::new().await;
        rig.status("waiting", true);
        let input = rig.input("git push", false);
        let (_c, kept, _) = rig.keeps(&input, None).await;
        rig.restarts(|_| ()).await;
        let with = |k: &str, v: Value| {
            let mut all = kept.clone();
            all[k] = v;
            all
        };
        for (what, input, kept) in [
            (
                "another call",
                rig.input("git push -f", false),
                kept.clone(),
            ),
            ("another id", input.clone(), with("id", json!("p1"))),
            (
                "another file",
                input.clone(),
                with("path", json!("/etc/passwd")),
            ),
            ("nonsense", input.clone(), json!([1])),
        ] {
            let c = rig.again(&input, Some(&kept)).await;
            assert_eq!(handed(c).await.0, LET_GO, "{what}");
            assert_eq!(rig.list(), [], "{what}");
        }
        // A second one beside the same prompt.
        let (_c, _, p) = rig.keeps(&input, Some(&kept)).await;
        let c = rig.again(&input, Some(&kept)).await;
        let (first, c) = handed(c).await;
        assert!(first.contains("kept"));
        assert_eq!(handed(c).await.0, LET_GO);
        assert_eq!(rig.list(), [p], "the first one has it");
    }

    /// What ends its wait says so, so that it doesn't come back: its prompt has to come up.
    #[tokio::test]
    async fn a_hook_that_would_come_back_is_told_when_it_is_let_go() {
        for subagent in [false, true] {
            let rig = Rig::new().await;
            rig.status(if subagent { "busy" } else { "waiting" }, true);
            let input = rig.input("git push", subagent);
            let (c, _, _) = rig.keeps(&input, None).await;
            rig.profiles.prompts().let_go(&rig.sid, false);
            assert_eq!(handed(c).await.0, LET_GO);
        }
    }

    #[tokio::test]
    async fn a_prompt_the_session_shows_is_allowed_from_a_view() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (c, p) = rig.waiting(false).await;
        assert_eq!((p.tool.as_str(), p.allowable), ("Bash", true));
        assert_eq!(rig.reported().prompt_hooks, std::slice::from_ref(&p.id));
        assert_eq!(rig.reported().needs, None, "Claude Code says that itself");
        let session = async {
            let said: Verdict = serde_json::from_str(&heard(c).await).unwrap();
            assert_eq!((said.allow, &said.digest), (true, &p.digest));
            // It runs, with no result yet.
            rig.status("busy", true);
        };
        let (r, ()) = tokio::join!(rig.answer(&p, true), session);
        assert!(r.ok, "{r:?}");
        until(|| rig.list().is_empty()).await;
        assert_eq!(error(&rig.answer(&p, true).await), MOVED_ON, "once");
    }

    #[tokio::test]
    async fn a_no_counts_once_claude_was_told_it() {
        for (text, want) in [
            (DENIED, "none"),
            (
                "The user doesn't want to proceed with this tool use.",
                ANSWERED_FIRST,
            ),
            ("pushed", ANSWERED_FIRST),
        ] {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (c, p) = rig.waiting(false).await;
            let session = async {
                let said: Verdict = serde_json::from_str(&heard(c).await).unwrap();
                assert!(!said.allow);
                rig.ran("git push", "t1", false, Some((text != "pushed", text)));
            };
            let (r, ()) = tokio::join!(rig.answer(&p, false), session);
            assert_eq!(error(&r), want, "{text}");
        }
    }

    #[tokio::test]
    async fn an_answer_for_anything_else_goes_nowhere() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (_c, p) = rig.waiting(false).await;
        let prompts = rig.profiles.prompts();
        for (session, id, digest) in [
            ("another", p.id.as_str(), p.digest.as_str()),
            (rig.sid.as_str(), "p0", p.digest.as_str()),
            (rig.sid.as_str(), p.id.as_str(), "0"),
            (rig.sid.as_str(), p.id.as_str(), ""),
        ] {
            for allow in [true, false] {
                let r = prompts.answer(session, id, verdict(allow, digest)).await;
                assert_eq!(error(&r), MOVED_ON, "{session} {id} {digest}");
            }
        }
        assert_eq!(rig.list(), [p], "it still waits");
    }

    #[tokio::test]
    async fn what_is_not_all_shown_can_only_be_denied() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let c = rig.hook(&rig.input("rm a\u{200b}b", false)).await;
        until(|| !rig.list().is_empty()).await;
        let p = rig.list().remove(0);
        let r = rig.answer(&p, true).await;
        assert!(error(&r).starts_with(BAD_ANSWER), "{r:?}");
        let session = async {
            assert!(heard(c).await.contains("\"allow\":false"));
            rig.ran("rm a\u{200b}b", "t1", false, Some((true, DENIED)));
        };
        let (r, ()) = tokio::join!(rig.answer(&p, false), session);
        assert!(r.ok, "{r:?}");
    }

    #[tokio::test]
    async fn a_prompt_answered_in_the_session_lets_its_hook_go() {
        // The session goes on.
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (c, _) = rig.waiting(false).await;
        rig.status("busy", true);
        assert_eq!(heard(c).await, "");
        // It stands at the next prompt already; the same call ran before, and says nothing.
        let rig = Rig::new().await;
        rig.status("waiting", true);
        rig.ran("git push", "t0", false, Some((false, "ok")));
        let (c, p) = rig.waiting(false).await;
        tokio::time::sleep(LOOK * 10).await;
        assert_eq!(rig.list(), [p], "still open");
        rig.ran("git push", "t1", false, Some((false, "ok")));
        assert_eq!(heard(c).await, "");
    }

    /// Right after it was answered there, before the hook is let go.
    #[tokio::test]
    async fn an_answer_that_comes_too_late_is_not_handed_over() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (c, p) = rig.waiting(false).await;
        rig.status("busy", true);
        let r = rig.answer(&p, true).await;
        assert!([ANSWERED_FIRST, MOVED_ON].contains(&error(&r)), "{r:?}");
        assert_eq!(heard(c).await, "");
    }

    #[tokio::test]
    async fn an_answer_after_one_on_its_way_to_the_hook_is_told_so() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (_c, p) = rig.waiting(false).await;
        // As the first one has it until the hook does.
        let first = {
            let mut held = rig.profiles.prompts().held();
            held.get_mut(&p.id).unwrap().give.take()
        };
        assert!(first.is_some() && rig.list().is_empty());
        assert_eq!(error(&rig.answer(&p, true).await), ANSWERED_FIRST);
    }

    /// Nobody answered it: the one who sent the answer is not told so.
    #[tokio::test]
    async fn an_answer_for_a_hook_let_go_meanwhile_found_no_hook() {
        for unseen in [false, true] {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (c, p) = rig.waiting(unseen).await;
            // The answer looks at the session's files first, and that takes until the hook is gone.
            let _stuck = Stuck::at(match unseen {
                true => super::subagent(&rig.transcript, AGENT).unwrap(),
                false => rig.transcript.clone(),
            });
            let goes = async { rig.profiles.prompts().let_go(&rig.sid, false) };
            let (r, ()) = tokio::join!(biased; rig.answer(&p, true), goes);
            assert_eq!(error(&r), NO_HOOK, "unseen: {unseen}");
            assert_eq!(heard(c).await, "");
        }
    }

    #[tokio::test]
    async fn a_session_that_a_move_stopped_takes_no_answer() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (_c, p) = rig.waiting(false).await;
        lock::set_moving(&rig.sid, "mini-1");
        lock::set_move_stopped(&rig.sid);
        for allow in [true, false] {
            assert_eq!(error(&rig.answer(&p, allow).await), STOPPED_FOR_MOVE);
        }
        assert_eq!(rig.list(), [p], "nothing was handed over");
    }

    /// The hook takes silence for an agent that hangs.
    #[tokio::test]
    async fn a_hook_hears_at_once_and_again_that_the_agent_is_there() {
        use super::super::dialogs::SILENT;
        let rig = Rig::new().await;
        for subagent in [true, false] {
            rig.status(if subagent { "busy" } else { "waiting" }, true);
            let mut c = rig.hook(&rig.input("git push", subagent)).await;
            let end = Instant::now() + SILENT * 4;
            while Instant::now() < end {
                let mut word = [0; 1];
                let read = tokio::time::timeout(SILENT, c.read_exact(&mut word)).await;
                read.expect("in time").expect("still there");
                assert_eq!(&word, b"\n");
            }
            drop(c);
            until(|| rig.list().is_empty()).await;
        }
    }

    /// A file that is never read to its end: to open it waits for somebody who writes.
    struct Stuck(PathBuf);

    impl Stuck {
        fn at(path: PathBuf) -> Stuck {
            let _ = std::fs::remove_file(&path);
            let c = std::ffi::CString::new(path.to_str().unwrap()).unwrap();
            // SAFETY: a valid path that ends in a zero.
            assert_eq!(unsafe { libc::mkfifo(c.as_ptr(), 0o600) }, 0);
            Stuck(path)
        }
    }

    impl Drop for Stuck {
        /// Lets go those who wait there, or the test's runtime would wait for them.
        fn drop(&mut self) {
            use std::os::unix::fs::OpenOptionsExt;
            let mut open = std::fs::File::options();
            open.read(true).write(true).custom_flags(libc::O_NONBLOCK);
            let _writer = open.open(&self.0);
            let _ = std::fs::remove_file(&self.0);
            std::thread::sleep(Duration::from_millis(100));
        }
    }

    /// The agent is well then, and would say so for good.
    #[tokio::test]
    async fn a_disk_that_hangs_holds_no_prompt_up() {
        for before in [true, false] {
            let rig = Rig::new().await;
            let at = rig.f.dir(1).join("sessions").join(own_file());
            let (c, _stuck) = if before {
                let stuck = Stuck::at(at);
                (rig.hook(&rig.input("git push", true)).await, stuck)
            } else {
                let (c, _) = rig.waiting(true).await;
                (c, Stuck::at(at))
            };
            assert_eq!(heard(c).await, "", "before: {before}");
            until(|| rig.list().is_empty()).await;
        }
    }

    /// Whether it is still open can't be told then, for the rest of the hook's time.
    #[test]
    fn a_disk_that_hangs_ends_the_wait_beside_a_prompt_that_is_shown() {
        // By hand: many looks may hang there by the end, and this one doesn't wait for them.
        let rt = tokio::runtime::Runtime::new().unwrap();
        let went = rt.block_on(async {
            let rig = Rig::new().await;
            rig.status("waiting", true);
            let (c, _) = rig.waiting(false).await;
            let _stuck = Stuck::at(rig.f.dir(1).join("sessions").join(own_file()));
            let went = tokio::time::timeout(READ * 6, handed(c)).await;
            went.map(|(answer, _)| answer)
        });
        rt.shutdown_background();
        assert_eq!(went.as_deref(), Ok(""));
    }

    #[tokio::test]
    async fn a_call_that_reads_in_two_ways_is_let_go_at_once() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let input = rig.input("git push", false).to_string();
        let twice = input.replace("{\"command\":", "{\"command\":\"ls\",\"command\":");
        assert_ne!(input, twice);
        let mut c = UnixStream::connect(socket(&rig.fleet)).await.unwrap();
        let line = format!("{{\"says\":true,\"hook\":{twice}}}\n");
        c.write_all(line.as_bytes()).await.unwrap();
        let mut word = [0; 1];
        let read = tokio::time::timeout(Duration::from_secs(20), c.read(&mut word)).await;
        let read = read.expect("let go").unwrap();
        assert_eq!(read, 0, "not even that somebody is there");
    }

    /// Hooks run where nothing can be asked too, and the session waits for them.
    #[tokio::test]
    async fn a_hook_whose_prompt_never_shows_is_let_go() {
        let rig = Rig::new().await;
        let c = rig.hook(&rig.input("git push", false)).await;
        assert_eq!(heard(c).await, "");
        assert!(rig.list().is_empty());
    }

    /// A hook that prints its answer exits at once, which closes its end before the agent has read its
    /// word. The next beat to it fails, and must not end the wait: the agent takes that word.
    #[tokio::test(start_paused = true)]
    async fn a_beat_to_a_hook_that_has_closed_does_not_end_the_wait_beside_it() {
        let (agent, hook) = UnixStream::pair().unwrap();
        drop(hook);
        let (_read, write) = agent.into_split();
        let write = tokio::sync::Mutex::new(write);
        // The clock is held: it moves on when nothing else can, so every beat is due, and fails.
        let ended =
            tokio::time::timeout(Duration::from_secs(60), super::super::dialogs::beat(&write));
        assert!(ended.await.is_err(), "the wait ended with the beat");
    }

    /// The same through the connection: the hook says its word and exits, and a beat fell due before the
    /// agent looked at the socket. The answer was used, and is told so.
    #[tokio::test]
    async fn an_answer_that_a_hook_used_and_left_is_said_to_be_taken_though_a_beat_fell_due() {
        let rig = Rig::new().await;
        let (c, p) = rig.waiting(true).await;
        let session = async {
            let (_, mut c) = handed(c).await;
            // A beat is due, and the runtime sees it before the hook's word.
            std::thread::sleep(Duration::from_millis(120));
            tokio::task::yield_now().await;
            c.write_all(PRINTS.as_bytes()).await.unwrap();
            drop(c);
        };
        let (r, ()) = tokio::join!(rig.answer(&p, true), session);
        assert!(r.ok, "{r:?}");
    }

    #[tokio::test]
    async fn a_subagents_prompt_makes_its_session_one_that_needs_input() {
        let rig = Rig::new().await;
        let (c, p) = rig.waiting(true).await;
        assert_eq!(p.agent.as_deref(), Some("general-purpose"));
        let s = rig.reported();
        assert_eq!(s.state, SessionState::Blocked);
        assert_eq!(s.status, Some(SessionStatus::Waiting));
        assert_eq!(s.waiting_for.as_deref(), Some("permission prompt"));
        assert_eq!(s.needs.as_deref(), Some("approve Bash: git push"));
        assert_eq!(s.prompt_hooks, std::slice::from_ref(&p.id));
        // Many looks at the server and the session later it still waits.
        tokio::time::sleep(ASK * 10).await;
        assert_eq!(rig.list(), std::slice::from_ref(&p));
        let session = async {
            assert!(heard(c).await.contains("\"allow\":true"));
        };
        let (r, ()) = tokio::join!(rig.answer(&p, true), session);
        assert!(r.ok, "{r:?}");
        until(|| rig.list().is_empty()).await;
        assert_eq!(rig.reported().needs, None);
    }

    /// The hook hides a subagent's prompt, so it goes as soon as the owner could miss it.
    #[tokio::test]
    async fn a_subagents_prompt_is_back_in_its_session_in_any_doubt() {
        type Event = fn(&Rig);
        let events: [(&str, Event); 9] = [
            ("the server is gone", |r| r.server(Server::Gone)),
            ("it lost the prompt", |r| r.server(Server::Behind)),
            ("somebody opens the session", |r| r.status("busy", false)),
            ("a view is about to", |r| {
                r.profiles.prompts().let_go(&r.sid, true)
            }),
            ("it is stopped or restarted", |r| {
                r.profiles.prompts().let_go(&r.sid, false)
            }),
            ("it moves", |r| lock::set_moving(&r.sid, "mini-1")),
            ("its process is gone", |r| {
                std::fs::remove_file(r.f.dir(1).join("sessions").join(own_file())).unwrap();
            }),
            ("the call is over", |r| {
                r.ran("git push", "t1", true, Some((true, "stopped")))
            }),
            ("the agent stops", |r| r.listener.abort()),
        ];
        for (what, happens) in events {
            let rig = Rig::new().await;
            let (c, p) = rig.waiting(true).await;
            tokio::time::sleep(ASK * 3).await;
            assert_eq!(rig.list().len(), 1, "{what}: before");
            happens(&rig);
            assert_eq!(heard(c).await, "", "{what}");
            until(|| rig.list().is_empty()).await;
            assert_eq!(rig.reported().needs, None, "{what}");
            let r = rig.answer(&p, true).await;
            assert!(
                [MOVED_ON, STOPPED_FOR_MOVE].contains(&error(&r)),
                "{what}: {r:?}"
            );
        }
    }

    #[tokio::test]
    async fn a_subagents_prompt_nobody_would_see_is_not_kept_at_all() {
        for (what, server, unwatched) in [
            ("open already", Server::Lists, false),
            ("no server", Server::Gone, true),
            ("a server that never lists it", Server::Behind, true),
        ] {
            let rig = Rig::new().await;
            rig.server(server);
            rig.status("busy", unwatched);
            let c = rig.hook(&rig.input("git push", true)).await;
            assert_eq!(heard(c).await, "", "{what}");
        }
        // Opened while the server takes its time.
        let rig = Rig::new().await;
        rig.server(Server::Hangs);
        let (c, _) = rig.waiting(true).await;
        rig.status("busy", false);
        assert_eq!(heard(c).await, "", "opened meanwhile");
    }

    /// Opening the session leaves a prompt alone that it shows anyway; a stop does not.
    #[tokio::test]
    async fn a_shown_prompt_stays_answerable_while_the_session_is_open() {
        let rig = Rig::new().await;
        rig.status("waiting", true);
        let (c, p) = rig.waiting(false).await;
        rig.status("waiting", false);
        rig.profiles.prompts().let_go(&rig.sid, true);
        rig.server(Server::Gone);
        tokio::time::sleep(ASK * 5).await;
        assert_eq!(rig.list(), [p]);
        rig.profiles.prompts().let_go(&rig.sid, false);
        assert_eq!(heard(c).await, "");
    }

    #[tokio::test]
    async fn an_allowed_call_whose_prompt_comes_up_after_all_is_unsure() {
        let rig = Rig::new().await;
        let (_c, _) = rig.waiting(true).await;
        let watch = {
            let held = rig.profiles.prompts().held();
            held.values().next().unwrap().watch.clone()
        };
        rig.status("waiting", true);
        let r = watch.confirmed(true, SETTLE * 3).await;
        assert_eq!(error(&r), ANSWER_UNSURE);
    }

    #[test]
    fn a_subagents_file_is_beside_its_sessions() {
        let t = Path::new("/p/s1.jsonl");
        let at = Path::new("/p/s1/subagents/agent-a1.jsonl");
        assert_eq!(subagent(t, "a1").as_deref(), Some(at));
        for odd in ["", "../x", "a/b", "a.b"] {
            assert_eq!(subagent(t, odd), None, "{odd}");
        }
    }
}
