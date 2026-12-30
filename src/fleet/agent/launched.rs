//! The agent's side of the launcher ([`crate::fleet::launcher`]): waiting on standby, saying
//! whether the server hears this agent, and handing over to another version.

use std::collections::BTreeMap;
use std::io::Write;
use std::os::fd::{FromRawFd, RawFd};
use std::os::unix::net::UnixStream;
use std::path::Path;
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::sync::watch;

use super::config::AgentConfig;
use super::instance::{self, InstanceLock};
use super::runner::Link;
use crate::fleet::launcher::proto::{FromWorker, ToWorker};
use crate::fleet::launcher::slots::Slots;
use crate::fleet::retry;
use crate::version::Version;

/// How often an agent on standby asks the server.
const ASK_EVERY: Duration = Duration::from_secs(5);
const ASK_TIMEOUT: Duration = Duration::from_secs(10);
/// How long another version is waited for. The launcher gives up on it sooner, but not while the
/// server doesn't answer.
const READY_WITHIN: Duration = Duration::from_secs(10 * 60);
/// How long the lock of the agent before this one is waited for.
const LOCK_WITHIN: Duration = Duration::from_secs(20);

#[derive(Clone, Debug, Default)]
struct Orders {
    active: bool,
    /// The launcher is gone.
    gone: bool,
    /// What came of [`FromWorker::Try`].
    tried: BTreeMap<String, Result<(), String>>,
}

/// What came of a version started beside this agent.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum StandBy {
    /// It can take over.
    Ready,
    /// It doesn't work here, and why.
    Bad(String),
    /// It ended, which says nothing about it.
    Ended(String),
    /// The server didn't answer all this time.
    NoAnswer,
}

/// This agent's line to the launcher that started it.
pub struct Launched {
    line: UnixStream,
    orders: watch::Sender<Orders>,
}

impl Launched {
    /// Take the descriptor the launcher passed. Before anything else could know its number.
    pub fn take(fd: RawFd) -> anyhow::Result<Arc<Launched>> {
        use crate::server::handoff::{fd_is_socket, set_cloexec};
        if fd < 3 || !fd_is_socket(fd) {
            bail!("--control-fd {fd} is not a socket");
        }
        // SAFETY: an open socket inherited from the launcher (checked above); this is its only
        // owner.
        let line = unsafe { UnixStream::from_raw_fd(fd) };
        set_cloexec(fd).context("marking the launcher's socket close-on-exec")?;
        Launched::on(line)
    }

    fn on(line: UnixStream) -> anyhow::Result<Arc<Launched>> {
        let reader = line.try_clone()?;
        reader.set_nonblocking(true)?;
        let reader = tokio::net::UnixStream::from_std(reader)?;
        let me = Arc::new(Launched {
            line,
            orders: watch::Sender::new(Orders::default()),
        });
        let orders = me.orders.clone();
        tokio::spawn(async move {
            let mut lines = BufReader::new(reader).lines();
            while let Ok(Some(l)) = lines.next_line().await {
                let Some(m) = ToWorker::parse(&l) else {
                    continue;
                };
                orders.send_modify(|o| match m {
                    ToWorker::Active => o.active = true,
                    ToWorker::Ready(v) => {
                        o.tried.insert(v, Ok(()));
                    }
                    ToWorker::Failed(v, why) => {
                        o.tried.insert(v, Err(why));
                    }
                });
            }
            orders.send_modify(|o| o.gone = true);
        });
        Ok(me)
    }

    fn say(&self, m: &FromWorker) {
        if let Err(e) = (&self.line).write_all(m.line().as_bytes()) {
            tracing::warn!("could not reach the launcher: {e}");
        }
    }

    async fn until(&self, f: impl Fn(&Orders) -> bool) -> Orders {
        let mut rx = self.orders.subscribe();
        let o = rx.wait_for(|o| f(o)).await.map(|o| o.clone());
        o.unwrap_or_default()
    }

    /// The launcher is gone: this agent has to end, so that one clean set starts.
    pub async fn gone(&self) {
        self.until(|o| o.gone).await;
    }

    /// Whether the launcher has told this process to be the agent, or does within a moment.
    pub async fn active_already(&self) -> bool {
        let wait = self.until(|o| o.active || o.gone);
        matches!(
            tokio::time::timeout(Duration::from_secs(1), wait).await,
            Ok(o) if o.active
        )
    }

    /// Wait to be told to be the agent, signed in to the server and changing nothing. `false`: the
    /// launcher is gone.
    pub async fn stand_by(&self, cfg: &AgentConfig) -> anyhow::Result<bool> {
        let link = Link::new(cfg)?;
        let ask = async {
            let mut ready = false;
            loop {
                let r = link
                    .send(
                        reqwest::Method::GET,
                        "/fleet/v1/whoami",
                        None::<&()>,
                        ASK_TIMEOUT,
                    )
                    .await;
                match &r {
                    Ok(_) if !ready => {
                        ready = true;
                        self.say(&FromWorker::Ready(env!("CARGO_PKG_VERSION").into()));
                    }
                    Err(e) if !ready => tracing::warn!("standby: not signed in yet: {e:#}"),
                    _ => self.say(&answer(r.as_ref().map(|_| ()))),
                }
                tokio::time::sleep(ASK_EVERY).await;
            }
        };
        tokio::select! {
            o = self.until(|o| o.active || o.gone) => Ok(o.active && !o.gone),
            () = ask => unreachable!("asks for ever"),
        }
    }

    /// How a report went.
    pub fn reported(&self, r: Result<(), &anyhow::Error>) {
        self.say(&match r {
            Ok(()) => FromWorker::Heard,
            Err(_) => answer(r),
        });
    }

    /// Have `version` started from its slot, and wait until it can take over.
    pub async fn try_version(&self, version: &str, fleet_dir: &Path) -> StandBy {
        self.orders.send_modify(|o| {
            o.tried.remove(version);
        });
        self.say(&FromWorker::Try(version.to_owned()));
        let wait = self.until(|o| o.gone || o.tried.contains_key(version));
        let Ok(o) = tokio::time::timeout(READY_WITHIN, wait).await else {
            return StandBy::NoAnswer;
        };
        match o.tried.get(version) {
            Some(Ok(())) => StandBy::Ready,
            // The launcher notes the ones it blames.
            Some(Err(why)) => match Slots::load(fleet_dir) {
                Some(s) if s.refused.contains_key(version) => StandBy::Bad(why.clone()),
                _ => StandBy::Ended(why.clone()),
            },
            None => StandBy::Ended("the launcher is gone".into()),
        }
    }

    /// Hand over to the version on standby. This process has to exit right after.
    pub fn switch(&self) {
        self.say(&FromWorker::Switch);
    }
}

/// What a call to the server says about it. An error from a proxy in front of it, or the server's
/// own, is no answer.
fn answer(r: Result<(), &anyhow::Error>) -> FromWorker {
    match r {
        Ok(()) => FromWorker::Answers,
        Err(e) => match retry::refused(e) {
            Some(r) if !r.status.is_server_error() => FromWorker::Answers,
            _ => FromWorker::Silent,
        },
    }
}

/// [`instance::acquire`], waiting for the agent this one follows to let go.
pub async fn lock(fleet_dir: &Path) -> anyhow::Result<InstanceLock> {
    let until = tokio::time::Instant::now() + LOCK_WITHIN;
    loop {
        match instance::acquire(fleet_dir) {
            Err(_) if tokio::time::Instant::now() < until => {
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            r => return r,
        }
    }
}

/// The version this agent last had started, kept beside `agent.toml`: with [`Slots::refused`] it
/// says which target not to try again.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Tried {
    /// The fleet's target then, and what was installed for it (Homebrew may be ahead).
    pub target: String,
    pub version: String,
    /// The `pooltime fleet update` it was tried for.
    pub nudge: Option<u64>,
}

const TRIED_FILE: &str = "update-tried.json";

impl Tried {
    pub fn load(dir: &Path) -> Tried {
        std::fs::read(dir.join(TRIED_FILE))
            .ok()
            .and_then(|b| serde_json::from_slice(&b).ok())
            .unwrap_or_default()
    }

    pub fn save(&self, dir: &Path) -> anyhow::Result<()> {
        crate::fsutil::atomic_write(&dir.join(TRIED_FILE), &serde_json::to_vec(self)?, 0o600)?;
        Ok(())
    }
}

/// The version that didn't work here and that `target` would bring again, and why it didn't.
/// `None` once `pooltime fleet update` was run since: that tries it once more.
pub fn refused(
    slots: &Slots,
    tried: &Tried,
    target: &Version,
    nudge: Option<u64>,
) -> Option<(String, String)> {
    let target: String = target.to_string();
    if nudge.is_some() && nudge != tried.nudge {
        return None;
    }
    let same = (tried.target == target).then_some(&tried.version);
    std::iter::once(&target)
        .chain(same)
        .find_map(|v| Some((v.clone(), slots.refused.get(v)?.clone())))
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_refused_version_is_tried_once_more_for_each_fleet_update() {
        let slots = Slots {
            current: "1.70.0".into(),
            refused: [("1.71.1".to_owned(), "it exited".to_owned())].into(),
            ..Default::default()
        };
        let v = |s: &str| Version::parse(s).unwrap();
        let mut tried = Tried {
            target: "1.71.0".into(),
            version: "1.71.1".into(),
            nudge: None,
        };
        let bad = Some(("1.71.1".to_owned(), "it exited".to_owned()));
        assert_eq!(refused(&slots, &tried, &v("1.71.1"), None), bad);
        // Homebrew brought a newer one than the target.
        assert_eq!(refused(&slots, &tried, &v("1.71.0"), None), bad);
        assert_eq!(refused(&slots, &tried, &v("1.72.0"), None), None);
        // Asked for by hand: once, though the server says so for half an hour.
        assert_eq!(refused(&slots, &tried, &v("1.71.0"), Some(7)), None);
        tried.nudge = Some(7);
        assert_eq!(refused(&slots, &tried, &v("1.71.0"), Some(7)), bad);
        assert_eq!(refused(&slots, &tried, &v("1.71.0"), Some(8)), None);
    }

    #[test]
    fn only_the_server_itself_counts_as_answering() {
        let e = |status: u16| {
            anyhow::Error::from(retry::Refused {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                retry_after: None,
                message: "x".into(),
                code: None,
            })
        };
        assert_eq!(answer(Ok(())), FromWorker::Answers);
        assert_eq!(answer(Err(&e(401))), FromWorker::Answers);
        assert_eq!(answer(Err(&e(422))), FromWorker::Answers);
        assert_eq!(answer(Err(&e(502))), FromWorker::Silent);
        let none = anyhow::anyhow!("connection refused");
        assert_eq!(answer(Err(&none)), FromWorker::Silent);
    }

    #[tokio::test]
    async fn another_version_is_waited_for() {
        let (ours, theirs) = UnixStream::pair().unwrap();
        let l = Launched::on(ours).unwrap();
        let w = {
            let l = l.clone();
            tokio::spawn(async move {
                let none = Path::new("/nonexistent");
                (
                    l.try_version("2", none).await,
                    l.try_version("3", none).await,
                )
            })
        };
        for line in ["ready 2\n", "failed 3 it exited\n"] {
            // It asks before it is answered.
            tokio::time::sleep(Duration::from_millis(50)).await;
            (&theirs).write_all(line.as_bytes()).unwrap();
        }
        let (two, three) = w.await.unwrap();
        assert_eq!(two, StandBy::Ready);
        assert_eq!(three, StandBy::Ended("it exited".into()));
        assert!(!l.active_already().await);
        drop(theirs);
        l.gone().await;
    }
}
