//! Answers to a session's plan, through the pooltime plugin's hook that waits beside it
//! (`pooltime agent dialog-hook`), as with a question dialog ([`super::dialogs`]). Claude Code's
//! background service is no way to a plan: 2.1.358 queues the words behind it, and says that it has
//! them.
//!
//! A hook waits for one plan, by the id of its call, and an answer names the plan it is for: no other
//! can get it. The plan stays usable in the session, and the first answer counts.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::atomic::{AtomicU64, Ordering};
use std::sync::{Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant};

use anyhow::bail;
use pooltime_plugin::WholePlan;
use serde_json::Value;
use tokio::io::{AsyncWriteExt, BufReader, Take};
use tokio::net::unix::{OwnedReadHalf, OwnedWriteHalf};
use tokio::sync::{oneshot, Notify};

use super::dialogs::{
    gone, of_subagent, row_of, say, whose, Changes, Rest, Word, CONFIRM, FIND, LOOK,
};
use super::profiles::ProfileSet;
use super::prompts::Asked;
use super::replies::NOT_CONFIRMED;
use crate::fleet::claude::arrived::{even, APPROVED};
use crate::fleet::claude::peek::{self, DialogRows};
use crate::fleet::claude::reply::REPLY_UNSURE;
use crate::fleet::plan::{self, Answer};
use crate::fleet::proto::{OpenPlan, SessionInfo, MOVED_ON, PLAN_ONLY_THERE};

/// How long an answer waits for the plan's hook: it comes a moment after the plan, and comes back when
/// the agent was restarted.
const HOOK: Duration = Duration::from_millis(if cfg!(test) { 300 } else { 10_000 });
/// An answer to it is on its way. The server knows by "try again when" that this passes.
const GOING: &str = "that plan is being answered: try again when that is done";

/// A hook that waits beside a plan.
pub(super) struct Held {
    /// Which hook: a plan may get a second one, which then has it.
    hook: u64,
    pub(super) session: String,
    shown: OpenPlan,
    whole: WholePlan,
    /// Gone once an answer was taken: the first one counts.
    give: Option<oneshot::Sender<Taken>>,
    /// As beside a question dialog.
    pub(super) rest: Option<Rest>,
}

impl Held {
    /// Whether a view can answer it: no answer is on its way, and the session still waits at it.
    fn open(&self) -> bool {
        self.give.is_some() && !self.rest.as_ref().is_some_and(Rest::rests)
    }
}

/// An answer on its way to a hook, and where to say that the hook has it.
type Taken = (Answer, oneshot::Sender<()>);

/// The hooks waiting on this machine, by the id of their plan's call.
#[derive(Default)]
pub struct Plans {
    held: Mutex<HashMap<String, Held>>,
    hooks: AtomicU64,
}

/// The plans in the transcript at `path`, read off the async threads.
async fn read(path: &Path) -> Option<DialogRows> {
    let path = path.to_owned();
    let rows = tokio::task::spawn_blocking(move || peek::plans(&path));
    rows.await.ok()?
}

/// Whether the transcript at `path` has the plan `id`, open or done.
pub(super) async fn has(path: &Path, id: &str) -> bool {
    let its = |r: DialogRows| is_open(&r, id) || r.done.iter().any(|d| d.id == id);
    read(path).await.is_some_and(its)
}

fn is_open(rows: &DialogRows, id: &str) -> bool {
    rows.open.iter().any(|(open, _)| open == id)
}

impl Plans {
    pub(super) fn held(&self) -> MutexGuard<'_, HashMap<String, Held>> {
        self.held.lock().unwrap_or_else(PoisonError::into_inner)
    }

    /// Say on each session which plan of it can be answered from a view.
    pub fn mark(&self, sessions: &mut [SessionInfo]) {
        for h in self.held().values().filter(|h| h.open()) {
            if let Some(s) = row_of(sessions, &h.session).map(|i| &mut sessions[i]) {
                s.plan = Some(h.shown.clone());
            }
        }
    }

    /// A hook waits beside the plan `id` of `session`.
    #[cfg(test)]
    pub fn hold(&self, session: &str, id: &str, text: &str) {
        let held = Held {
            hook: 0,
            session: session.to_owned(),
            shown: plan::shown(id, text),
            whole: plan::whole(id, text),
            give: Some(oneshot::channel().0),
            rest: Some(Rest::default()),
        };
        self.held().insert(id.to_owned(), held);
    }

    /// The plan of `session` that a view can answer, for one that opened it.
    pub fn whole(&self, session: &str) -> Option<WholePlan> {
        let held = self.held();
        let mut its = held.values().filter(|h| h.session == session && h.open());
        its.next().map(|h| h.whole.clone())
    }

    /// Whether a hook waits beside a plan of `session`.
    pub(super) fn any(&self, session: &str) -> bool {
        self.held().values().any(|h| h.session == session)
    }

    /// Whether a hook waits beside the plan `id`: its session runs then.
    pub fn waits(&self, id: &str) -> bool {
        self.held().contains_key(id)
    }

    /// Give `answer` to the plan it names, in `session` with its transcript at `transcript`. It is
    /// there once this is `Ok`. An error that doesn't say [`REPLY_UNSURE`] means that it went nowhere.
    pub async fn answer(
        &self,
        session: &str,
        transcript: &Path,
        answer: Answer,
    ) -> anyhow::Result<()> {
        let id = answer.dialog.clone();
        let until = Instant::now() + HOOK;
        let give = loop {
            crate::fleet::claude::lock::refuse_reply_if_stopped(&[session])?;
            if !read(transcript).await.is_some_and(|r| is_open(&r, &id)) {
                bail!(MOVED_ON);
            }
            if let Some(h) = self.held().get_mut(&id).filter(|h| h.session == session) {
                match h.give.take() {
                    Some(give) => break give,
                    None => bail!(GOING),
                }
            }
            if Instant::now() >= until {
                bail!(PLAN_ONLY_THERE);
            }
            tokio::time::sleep(LOOK).await;
        };
        let (told, has) = oneshot::channel();
        if give.send((answer.clone(), told)).is_err() || has.await.is_err() {
            // It ended meanwhile, with nothing printed: the plan was answered in the session, or stands.
            if read(transcript).await.is_none_or(|r| is_open(&r, &id)) {
                bail!(PLAN_ONLY_THERE);
            }
        }
        confirmed(transcript, &answer).await
    }
}

/// Whether the session took `answer`, once its transcript says so.
async fn confirmed(transcript: &Path, answer: &Answer) -> anyhow::Result<()> {
    let until = Instant::now() + CONFIRM;
    while Instant::now() < until {
        let rows = read(transcript).await;
        let done = rows.and_then(|r| r.done.into_iter().find(|d| d.id == answer.dialog));
        if let Some(d) = done {
            let ours = match &answer.refused {
                None => !d.failed && d.said.trim_start().starts_with(APPROVED),
                Some(words) => d.failed && even(&d.said).contains(&even(&plan::refusal(words))),
            };
            // The owner was faster in the session: Claude Code ignores what a hook says after that.
            return match ours {
                true => Ok(()),
                false => bail!(MOVED_ON),
            };
        }
        tokio::time::sleep(LOOK.min(Duration::from_millis(200))).await;
    }
    bail!("{NOT_CONFIRMED}; {REPLY_UNSURE}")
}

/// Keeps a hook with the input `hook` until its plan is answered, here or elsewhere, or it is gone.
/// Whether it was handed an answer. `known`: the plan it is beside, for one that was here before.
pub(super) async fn beside(
    (hook, known): (Value, Option<String>),
    read: &mut BufReader<Take<OwnedReadHalf>>,
    write: &mut OwnedWriteHalf,
    (profiles, dirs, changed): (&ProfileSet, Vec<PathBuf>, &Notify),
) -> bool {
    let of_subagent = of_subagent(&hook);
    let its = move || Some((plan::text(&hook)?.to_owned(), whose(&hook, dirs)?));
    let Ok(Some((text, asked))) = tokio::task::spawn_blocking(its).await else {
        return false;
    };
    let Asked {
        session,
        transcript,
        ..
    } = asked;
    let found = tokio::time::timeout(FIND, find(&transcript, &text, known));
    let id = tokio::select! {
        id = found => id.ok().flatten(),
        () = gone(read) => None,
    };
    let Some(id) = id else { return false };
    if say(write, &Word::Beside(id.clone())).await.is_err() {
        return false;
    }
    let plans = &profiles.dialogs().plans;
    let hook = plans.hooks.fetch_add(1, Ordering::Relaxed);
    let (give, mut taken) = oneshot::channel();
    let rest = (!of_subagent).then(Rest::default);
    let rests = rest.as_ref().map(Rest::over).unwrap_or_default();
    let held = Held {
        rest,
        hook,
        session: session.clone(),
        shown: plan::shown(&id, &text),
        whole: plan::whole(&id, &text),
        give: Some(give),
    };
    plans.held().insert(id.clone(), held);
    let _held = Release {
        plans,
        id: &id,
        hook,
        changed,
    };
    changed.notify_one();
    tracing::debug!(%session, "a hook waits beside a plan");
    tokio::select! {
        biased;
        t = &mut taken => {
            let Ok((answer, told)) = t else { return false };
            if hand(write, &answer).await.is_err() {
                return false;
            }
            let _ = told.send(());
            return true;
        }
        () = over(&transcript, &id) => {
            tracing::debug!(%session, "a plan was answered elsewhere; its hook ends");
        }
        () = rests.notified() => {
            tracing::debug!(%session, "a session with a plan does nothing; the plan's hook ends");
        }
        () = gone(read) => {}
    }
    false
}

async fn hand(write: &mut OwnedWriteHalf, answer: &Answer) -> anyhow::Result<()> {
    let mut line = serde_json::to_vec(answer)?;
    line.push(b'\n');
    write.write_all(&line).await?;
    // The hook may have read it, and be done already.
    let _ = write.shutdown().await;
    Ok(())
}

/// The id of the one open plan that says `text`, once the transcript has it. For a hook that knows its
/// plan, that one or none.
async fn find(transcript: &Path, text: &str, known: Option<String>) -> Option<String> {
    let mut watch = Changes::default();
    loop {
        if watch.changed(transcript) {
            if let Some(rows) = read(transcript).await {
                match &known {
                    Some(id) => return is_open(&rows, id).then(|| id.clone()),
                    None => {
                        if let Some(id) = peek::only_plan(&rows, text) {
                            return Some(id);
                        }
                    }
                }
            }
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Resolves when the plan `id` is open no more.
async fn over(transcript: &Path, id: &str) {
    let mut watch = Changes::default();
    loop {
        // One that can't be read now says nothing.
        if watch.changed(transcript) && read(transcript).await.is_some_and(|r| !is_open(&r, id)) {
            return;
        }
        tokio::time::sleep(LOOK).await;
    }
}

/// Takes the hook off the list when its connection is done with, however that ends.
struct Release<'a> {
    plans: &'a Plans,
    id: &'a str,
    hook: u64,
    changed: &'a Notify,
}

impl Drop for Release<'_> {
    fn drop(&mut self) {
        let mut held = self.plans.held();
        if held.get(self.id).is_some_and(|h| h.hook == self.hook) {
            held.remove(self.id);
        }
        drop(held);
        self.changed.notify_one();
    }
}
