//! The server's side of `pooltime fleet update`: an admin view asks the fleet server to update
//! its own host (a detached `pooltime server self-update`) and to hurry every agent onto the
//! fleet's version (a nudge in report answers). See
//! `docs/superpowers/specs/2026-12-19-fleet-update-command-design.md`.

use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use anyhow::{anyhow, Context};
use async_trait::async_trait;

use super::update::Policy;
use crate::fleet::proto::{ServerUpdate, TargetPolicy};
use crate::fleet::selfupdate;
use crate::version::Version;

/// The last nudge, in the fleet dir, so it outlives the restart the self-update causes.
pub const NUDGE_FILE: &str = "update-nudge.json";
/// How long agents are told about a nudge.
pub const NUDGE_FOR: Duration = Duration::from_secs(30 * 60);
/// One update request per this long; another one in the window gets the first one's answer.
const RATE: Duration = Duration::from_secs(60);
/// How long the newest release is remembered (unauthenticated GitHub allows 60 lookups an hour).
const LATEST_TTL: Duration = Duration::from_secs(10 * 60);
/// An update request asks GitHub afresh, so a release that just landed is seen, but no more
/// often than this.
const FRESH_EVERY: Duration = Duration::from_secs(2 * 60);
/// How long asking GitHub may take.
const LATEST_TIMEOUT: Duration = Duration::from_secs(10);

/// What updating the server's host needs from the machine it runs on.
#[async_trait]
pub trait Starter: Send + Sync {
    /// The newest release.
    async fn latest(&self) -> anyhow::Result<Version>;
    /// The version of the binary installed now.
    fn installed(&self) -> Option<Version>;
    /// Why this host can't update itself, or `None` when it can.
    fn blocked(&self) -> Option<String>;
    /// Start `pooltime server self-update --yes` (with `restart_stale`: `--restart-stale`)
    /// outside this server's process tree, without waiting for it.
    fn start(&self, restart_stale: bool) -> anyhow::Result<()>;
    /// The host's last self-update.
    fn attempt(&self) -> Option<selfupdate::Attempt>;
}

/// A [`Starter`] in the server's settings.
#[derive(Clone)]
pub struct StarterRef(pub Arc<dyn Starter>);

impl std::fmt::Debug for StarterRef {
    fn fmt(&self, f: &mut std::fmt::Formatter<'_>) -> std::fmt::Result {
        f.write_str("Starter")
    }
}

/// Update requests and the nudge.
pub struct RemoteUpdate {
    dir: Option<PathBuf>,
    starter: Option<Arc<dyn Starter>>,
    running: Version,
    nudge: Mutex<Option<u64>>,
    latest: tokio::sync::Mutex<Option<(tokio::time::Instant, Version)>>,
    last: Mutex<Option<(Instant, ServerUpdate)>>,
    /// The newest release as last heard; not locked while GitHub is asked, as `latest` is.
    known: Mutex<Option<(tokio::time::Instant, Version)>>,
    /// When [`RemoteUpdate::latest_known`] last asked.
    asked: Mutex<Option<Instant>>,
}

impl RemoteUpdate {
    /// Requests for a server running `running`, keeping the nudge in `dir` (none: in memory).
    pub fn new(
        dir: Option<PathBuf>,
        starter: Option<Arc<dyn Starter>>,
        running: Version,
    ) -> RemoteUpdate {
        let nudge = dir.as_deref().and_then(load_nudge);
        RemoteUpdate {
            dir,
            starter,
            running,
            nudge: Mutex::new(nudge),
            latest: tokio::sync::Mutex::new(None),
            last: Mutex::new(None),
            known: Mutex::new(None),
            asked: Mutex::new(None),
        }
    }

    /// The nudge to send agents now (`now_ms`): the last one, while under [`NUDGE_FOR`] old.
    pub fn nudge_ms(&self, now_ms: u64) -> Option<u64> {
        let n = (*self.nudge.lock().unwrap_or_else(|e| e.into_inner()))?;
        (now_ms.saturating_sub(n) < NUDGE_FOR.as_millis() as u64).then_some(n)
    }

    /// The newest release: remembered for [`LATEST_TTL`], or with `fresh` (an update request)
    /// for [`FRESH_EVERY`]. A failed lookup falls back to the one remembered.
    async fn latest(&self, fresh: bool) -> Option<Version> {
        let starter = self.starter.as_ref()?;
        let mut cached = self.latest.lock().await;
        if let Some((at, v)) = &*cached {
            let keep = if fresh { FRESH_EVERY } else { LATEST_TTL };
            if at.elapsed() < keep {
                return Some(v.clone());
            }
        }
        let stale = cached.as_ref().map(|(_, v)| v.clone());
        match tokio::time::timeout(LATEST_TIMEOUT, starter.latest()).await {
            Ok(Ok(v)) => {
                *cached = Some((tokio::time::Instant::now(), v.clone()));
                *self.known.lock().unwrap_or_else(|e| e.into_inner()) = cached.clone();
                Some(v)
            }
            Ok(Err(e)) => {
                tracing::warn!("fleet update: the newest release: {e:#}");
                stale
            }
            Err(_) => {
                tracing::warn!("fleet update: asking GitHub took over {LATEST_TIMEOUT:?}");
                stale
            }
        }
    }

    /// Whether this server can find out the newest release at all.
    pub fn finds_releases(&self) -> bool {
        self.starter.is_some()
    }

    /// The newest release as last heard, asking again in the background once that is old.
    pub fn latest_known(self: &Arc<Self>) -> Option<Version> {
        let known = self.known.lock().unwrap_or_else(|e| e.into_inner()).clone();
        let old = known
            .as_ref()
            .is_none_or(|(at, _)| at.elapsed() >= LATEST_TTL);
        let mut asked = self.asked.lock().unwrap_or_else(|e| e.into_inner());
        // Every report comes by here: a lookup that fails isn't tried again at each.
        if old && asked.is_none_or(|t| t.elapsed() >= FRESH_EVERY) {
            *asked = Some(Instant::now());
            let me = self.clone();
            tokio::spawn(async move { me.latest(false).await });
        }
        known.map(|(_, v)| v)
    }

    /// Where things stand, for `GET /fleet/v1/update`.
    pub async fn status(
        &self,
        policy: &Policy,
        agents_target: Option<String>,
        now_ms: u64,
    ) -> ServerUpdate {
        self.status_with(policy, agents_target, now_ms, false).await
    }

    async fn status_with(
        &self,
        policy: &Policy,
        agents_target: Option<String>,
        now_ms: u64,
        fresh: bool,
    ) -> ServerUpdate {
        let target = match policy {
            Policy::Pinned(p) => Some(p.clone()),
            _ => self.latest(fresh).await,
        };
        ServerUpdate {
            running: self.running.to_string(),
            installed: self
                .starter
                .as_ref()
                .and_then(|s| s.installed())
                .map(|v| v.to_string()),
            target: target.map(|t| selfupdate::server_target(policy, &t).to_string()),
            agents_target,
            policy: match policy {
                Policy::Server => TargetPolicy::Server,
                Policy::Latest => TargetPolicy::Latest,
                Policy::Pinned(_) => TargetPolicy::Pinned,
            },
            attempt: self.starter.as_ref().and_then(|s| s.attempt()),
            nudge_ms: self.nudge_ms(now_ms),
            action: None,
            reason: None,
            keeps_ssh: false,
            rollout: None,
        }
    }

    /// `POST /fleet/v1/update`: update the host if it is behind, and (unless `check`) nudge the
    /// agents. At most one real request per [`RATE`]; another gets the first one's answer.
    pub async fn request(
        &self,
        policy: &Policy,
        agents_target: Option<String>,
        check: bool,
        now_ms: u64,
    ) -> ServerUpdate {
        if !check {
            if let Some((at, answer)) = &*self.last.lock().unwrap_or_else(|e| e.into_inner()) {
                if at.elapsed() < RATE {
                    return answer.clone();
                }
            }
        }
        let mut st = self.status_with(policy, agents_target, now_ms, true).await;
        let target = st.target.as_deref().and_then(Version::parse);
        let installed = st.installed.as_deref().and_then(Version::parse);
        let (action, reason, start) = match (&self.starter, target) {
            (None, _) => (
                "blocked",
                Some(
                    "this server can't tell how it was installed, so it can't update itself".into(),
                ),
                None,
            ),
            (_, None) => (
                "unknown",
                Some("couldn't ask GitHub for the newest release; try again shortly".into()),
                None,
            ),
            (Some(s), Some(t)) => {
                let stale_binary = installed.as_ref().is_none_or(|i| *i < t);
                if self.running >= t && !stale_binary {
                    ("current", None, None)
                } else if let Some(why) = s.blocked() {
                    ("blocked", Some(why), None)
                } else if !stale_binary {
                    // The newest is installed, but this process is older: only restart.
                    ("restarting", None, Some(true))
                } else {
                    ("updating", None, Some(false))
                }
            }
        };
        st.action = Some(action.to_owned());
        st.reason = reason;
        if check {
            return st;
        }
        let mut nudge = true;
        if let (Some(s), Some(stale)) = (&self.starter, start) {
            if let Err(e) = s.start(stale) {
                st.action = Some("blocked".into());
                st.reason = Some(format!("couldn't start the self-update: {e:#}"));
                nudge = false;
            }
        }
        if nudge {
            *self.nudge.lock().unwrap_or_else(|e| e.into_inner()) = Some(now_ms);
            if let Some(dir) = &self.dir {
                if let Err(e) = save_nudge(dir, now_ms) {
                    tracing::warn!("fleet update: keeping the nudge: {e:#}");
                }
            }
            st.nudge_ms = Some(now_ms);
        }
        *self.last.lock().unwrap_or_else(|e| e.into_inner()) = Some((Instant::now(), st.clone()));
        st
    }
}

fn load_nudge(dir: &Path) -> Option<u64> {
    let v: serde_json::Value =
        serde_json::from_slice(&std::fs::read(dir.join(NUDGE_FILE)).ok()?).ok()?;
    v["at_ms"].as_u64()
}

fn save_nudge(dir: &Path, at_ms: u64) -> anyhow::Result<()> {
    crate::fleet::tls::create_private_dir(dir)?;
    let body = serde_json::to_vec(&serde_json::json!({ "at_ms": at_ms }))?;
    crate::fsutil::atomic_write(&dir.join(NUDGE_FILE), &body, 0o600)?;
    Ok(())
}

/// A file's (mtime, size).
type Stamp = (Option<std::time::SystemTime>, u64);

/// The real host: captured when the server starts (on Linux a binary renamed over can't be
/// looked up from the running process later).
pub struct RealStarter {
    paths: crate::config::Paths,
    /// The stable path of the installed binary.
    bin: PathBuf,
    method: crate::cli::update::Method,
    uid: u32,
    timer_files: Vec<PathBuf>,
    /// The installed binary's version, by its (mtime, size).
    installed: Mutex<Option<(Stamp, Version)>>,
}

impl RealStarter {
    /// For the server running under `paths`; `None` when its install can't be found.
    pub fn capture(paths: &crate::config::Paths) -> Option<Arc<dyn Starter>> {
        let found = (|| {
            let (exe, method) = crate::cli::update::this_install()?;
            let env = crate::service::Env::from_process(paths)?;
            let bin = crate::cli::update::installed_bin(&method, &exe);
            anyhow::Ok(RealStarter {
                paths: paths.clone(),
                bin,
                method,
                uid: env.uid,
                timer_files: selfupdate::timer_paths(&env),
                installed: Mutex::new(None),
            })
        })();
        match found {
            Ok(s) => Some(Arc::new(s)),
            Err(e) => {
                tracing::warn!("fleet update: this server can't update itself: {e:#}");
                None
            }
        }
    }

    fn run(program: &str, args: &[String]) -> anyhow::Result<()> {
        let out = std::process::Command::new(program)
            .args(args)
            .stdin(std::process::Stdio::null())
            .output()
            .with_context(|| format!("run {program}"))?;
        if out.status.success() {
            return Ok(());
        }
        let err = String::from_utf8_lossy(&out.stderr);
        Err(anyhow!(
            "{program} exited with {}: {}",
            out.status,
            err.trim().lines().last().unwrap_or("")
        ))
    }
}

#[async_trait]
impl Starter for RealStarter {
    async fn latest(&self) -> anyhow::Result<Version> {
        let tag = crate::cli::update::latest_release_tag().await?;
        Version::parse(&tag).ok_or_else(|| anyhow!("the latest release has no version tag ({tag})"))
    }

    fn installed(&self) -> Option<Version> {
        let meta = std::fs::metadata(&self.bin).ok()?;
        let stamp = (meta.modified().ok(), meta.len());
        let mut cached = self.installed.lock().unwrap_or_else(|e| e.into_inner());
        if let Some((s, v)) = &*cached {
            if *s == stamp {
                return Some(v.clone());
            }
        }
        let v = crate::release::probe_version(&self.bin)?;
        *cached = Some((stamp, v.clone()));
        Some(v)
    }

    fn blocked(&self) -> Option<String> {
        if let Some(why) = selfupdate::cannot_update(&self.method) {
            return Some(why);
        }
        use crate::fleet::service::{daemon_path, status, Job, Role, Status};
        use crate::service::upgrade::Live;
        let job = Job::new(Role::Server);
        let pool = crate::cli::update::system(&self.paths)
            .supervisor()
            .is_some();
        let server = matches!(status(&job, &self.paths), Ok(Status::Installed { .. }));
        if cfg!(target_os = "macos") && daemon_path(&job).exists() {
            return Some(
                "the fleet server is a headless launchd daemon, which only root can restart: \
                 update it on its host"
                    .into(),
            );
        }
        if !pool && !server {
            return Some(
                "nothing here could restart it: no pool service and no fleet server service is \
                 installed (`pooltime server service install`)"
                    .into(),
            );
        }
        if cfg!(target_os = "macos") && !self.timer_files.iter().all(|p| p.exists()) {
            return Some(
                "on macOS it starts through the self-update timer: on the host, turn it on once \
                 with `pooltime server self-update --timer on`"
                    .into(),
            );
        }
        None
    }

    fn start(&self, restart_stale: bool) -> anyhow::Result<()> {
        if cfg!(target_os = "macos") {
            if restart_stale {
                anyhow::bail!(
                    "on macOS the timer job only installs: on the host run `pooltime server \
                     self-update --restart-stale`"
                );
            }
            return Self::run(
                "launchctl",
                &[
                    "kickstart".into(),
                    format!("gui/{}/{}", self.uid, selfupdate::TIMER_LABEL),
                ],
            );
        }
        let timer = self.timer_files.iter().all(|p| p.exists());
        if timer && !restart_stale {
            // Its unit has the service's environment already.
            return Self::run(
                "systemctl",
                &[
                    "--user".into(),
                    "start".into(),
                    "--no-block".into(),
                    format!("{}.service", selfupdate::TIMER_UNIT),
                ],
            );
        }
        let mut args: Vec<String> = vec![
            "--user".into(),
            "--no-block".into(),
            "--collect".into(),
            format!("--unit=pooltime-self-update-now-{}", crate::util::now_ms()),
            format!("--setenv=POOLTIME_HOME={}", self.paths.home.display()),
            format!("--setenv=PATH={}", crate::fleet::service::service_path()),
            self.bin.to_string_lossy().into_owned(),
            "server".into(),
            "self-update".into(),
            "--yes".into(),
        ];
        if restart_stale {
            args.push("--restart-stale".into());
        }
        Self::run("systemd-run", &args)
    }

    fn attempt(&self) -> Option<selfupdate::Attempt> {
        selfupdate::load(&self.paths.fleet_dir())
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[derive(Default)]
    struct Fake {
        latest: Option<Version>,
        installed: Option<Version>,
        blocked: Option<String>,
        start_fails: bool,
        started: Mutex<Vec<bool>>,
        asked: Mutex<u32>,
    }

    #[async_trait]
    impl Starter for Fake {
        async fn latest(&self) -> anyhow::Result<Version> {
            *self.asked.lock().unwrap() += 1;
            self.latest.clone().ok_or_else(|| anyhow!("offline"))
        }
        fn installed(&self) -> Option<Version> {
            self.installed.clone()
        }
        fn blocked(&self) -> Option<String> {
            self.blocked.clone()
        }
        fn start(&self, stale: bool) -> anyhow::Result<()> {
            if self.start_fails {
                anyhow::bail!("Failed to connect to bus");
            }
            self.started.lock().unwrap().push(stale);
            Ok(())
        }
        fn attempt(&self) -> Option<selfupdate::Attempt> {
            None
        }
    }

    fn remote(fake: Fake, running: &str, dir: Option<PathBuf>) -> (RemoteUpdate, Arc<Fake>) {
        let fake = Arc::new(fake);
        let r = RemoteUpdate::new(dir, Some(fake.clone() as Arc<dyn Starter>), v(running));
        (r, fake)
    }

    /// A [`Starter`] whose newest release changes, as when a release lands between two runs.
    #[derive(Default)]
    struct Moving {
        latest: Mutex<Option<Version>>,
        started: Mutex<Vec<bool>>,
        asked: Mutex<u32>,
    }

    #[async_trait]
    impl Starter for Moving {
        async fn latest(&self) -> anyhow::Result<Version> {
            *self.asked.lock().unwrap() += 1;
            self.latest
                .lock()
                .unwrap()
                .clone()
                .ok_or_else(|| anyhow!("offline"))
        }
        fn installed(&self) -> Option<Version> {
            Some(v("1.26.0"))
        }
        fn blocked(&self) -> Option<String> {
            None
        }
        fn start(&self, stale: bool) -> anyhow::Result<()> {
            self.started.lock().unwrap().push(stale);
            Ok(())
        }
        fn attempt(&self) -> Option<selfupdate::Attempt> {
            None
        }
    }

    #[tokio::test]
    async fn an_update_request_sees_a_release_that_just_landed() {
        let m = Arc::new(Moving::default());
        *m.latest.lock().unwrap() = Some(v("1.26.0"));
        let r = RemoteUpdate::new(None, Some(m.clone() as Arc<dyn Starter>), v("1.26.0"));
        // Status (the view, the phone) is served from the cache.
        r.status(&Policy::Server, None, 0).await;
        assert_eq!(
            r.request(&Policy::Server, None, true, 0)
                .await
                .action
                .as_deref(),
            Some("current")
        );
        // A release lands; the owner asks again right away.
        *m.latest.lock().unwrap() = Some(v("1.26.1"));
        tokio::time::pause();
        tokio::time::advance(FRESH_EVERY).await;
        let st = r.request(&Policy::Server, None, false, 0).await;
        assert_eq!(st.target.as_deref(), Some("1.26.1"));
        assert_eq!(st.action.as_deref(), Some("updating"));
        assert_eq!(*m.started.lock().unwrap(), [false]);
        // Plain status still uses the cache, and asks don't hammer GitHub.
        let asked = *m.asked.lock().unwrap();
        r.status(&Policy::Server, None, 0).await;
        r.request(&Policy::Server, None, true, 0).await;
        assert_eq!(
            *m.asked.lock().unwrap(),
            asked,
            "within FRESH_EVERY: the cache"
        );
    }

    #[tokio::test]
    async fn a_failed_fresh_lookup_falls_back_to_the_cached_release() {
        let m = Arc::new(Moving::default());
        *m.latest.lock().unwrap() = Some(v("1.26.1"));
        let r = RemoteUpdate::new(None, Some(m.clone() as Arc<dyn Starter>), v("1.26.0"));
        r.status(&Policy::Server, None, 0).await;
        *m.latest.lock().unwrap() = None;
        tokio::time::pause();
        tokio::time::advance(FRESH_EVERY).await;
        let st = r.request(&Policy::Server, None, true, 0).await;
        assert_eq!(st.target.as_deref(), Some("1.26.1"));
    }

    #[tokio::test]
    async fn behind_starts_an_update_and_nudges() {
        let dir = tempfile::tempdir().unwrap();
        let (r, f) = remote(
            Fake {
                latest: Some(v("1.24.0")),
                installed: Some(v("1.23.1")),
                ..Default::default()
            },
            "1.23.1",
            Some(dir.path().to_path_buf()),
        );
        // A check says so and does nothing.
        let st = r.request(&Policy::Server, None, true, 1000).await;
        assert_eq!(st.action.as_deref(), Some("updating"));
        assert_eq!(st.target.as_deref(), Some("1.24.0"));
        assert!(f.started.lock().unwrap().is_empty());
        assert_eq!(r.nudge_ms(1000), None);
        // The real one starts it and nudges, kept across a restart.
        let st = r.request(&Policy::Server, None, false, 1000).await;
        assert_eq!(st.action.as_deref(), Some("updating"));
        assert_eq!(*f.started.lock().unwrap(), [false]);
        assert_eq!(st.nudge_ms, Some(1000));
        let again = RemoteUpdate::new(Some(dir.path().to_path_buf()), None, v("1.24.0"));
        assert_eq!(again.nudge_ms(1000 + 60_000), Some(1000));
        assert_eq!(again.nudge_ms(1000 + NUDGE_FOR.as_millis() as u64), None);
        // A second request within the minute gets the same answer, starting nothing.
        r.request(&Policy::Server, None, false, 2000).await;
        assert_eq!(f.started.lock().unwrap().len(), 1);
        // The newest release was asked once.
        assert_eq!(*f.asked.lock().unwrap(), 1);
    }

    #[tokio::test]
    async fn current_blocked_stale_and_unknown() {
        // Current: nothing started, but agents are still hurried.
        let (r, f) = remote(
            Fake {
                latest: Some(v("1.24.0")),
                installed: Some(v("1.24.0")),
                ..Default::default()
            },
            "1.24.0",
            None,
        );
        let st = r.request(&Policy::Server, None, false, 5).await;
        assert_eq!(st.action.as_deref(), Some("current"));
        assert!(f.started.lock().unwrap().is_empty());
        assert_eq!(r.nudge_ms(5), Some(5));
        // The newest installed but this process older: restart only.
        let (r, f) = remote(
            Fake {
                latest: Some(v("1.24.0")),
                installed: Some(v("1.24.0")),
                ..Default::default()
            },
            "1.23.1",
            None,
        );
        assert_eq!(
            r.request(&Policy::Server, None, false, 5)
                .await
                .action
                .as_deref(),
            Some("restarting")
        );
        assert_eq!(*f.started.lock().unwrap(), [true]);
        // Blocked: said why, agents still hurried.
        let (r, _) = remote(
            Fake {
                latest: Some(v("1.24.0")),
                installed: Some(v("1.23.1")),
                blocked: Some("installed with Homebrew".into()),
                ..Default::default()
            },
            "1.23.1",
            None,
        );
        let st = r.request(&Policy::Server, None, false, 5).await;
        assert_eq!(st.action.as_deref(), Some("blocked"));
        assert!(st.reason.unwrap().contains("Homebrew"));
        assert_eq!(st.nudge_ms, Some(5));
        // A start that fails: blocked, and nobody nudged.
        let (r, _) = remote(
            Fake {
                latest: Some(v("1.24.0")),
                installed: Some(v("1.23.1")),
                start_fails: true,
                ..Default::default()
            },
            "1.23.1",
            None,
        );
        let st = r.request(&Policy::Server, None, false, 5).await;
        assert_eq!(st.action.as_deref(), Some("blocked"));
        assert!(st.reason.unwrap().contains("bus"));
        assert_eq!(r.nudge_ms(5), None);
        // GitHub unreachable.
        let (r, _) = remote(Fake::default(), "1.23.1", None);
        assert_eq!(
            r.request(&Policy::Server, None, false, 5)
                .await
                .action
                .as_deref(),
            Some("unknown")
        );
    }

    #[tokio::test]
    async fn a_pin_is_the_target_and_never_needs_github() {
        let (r, f) = remote(
            Fake {
                installed: Some(v("1.23.1")),
                ..Default::default()
            },
            "1.23.1",
            None,
        );
        let pin = Policy::Pinned(v("1.23.5"));
        let st = r.request(&pin, Some("1.23.5".into()), false, 5).await;
        assert_eq!(st.target.as_deref(), Some("1.23.5"));
        assert_eq!(st.action.as_deref(), Some("updating"));
        assert_eq!(*f.asked.lock().unwrap(), 0);
        // Past the pin: current (never back).
        let (r, _) = remote(
            Fake {
                installed: Some(v("1.24.0")),
                ..Default::default()
            },
            "1.24.0",
            None,
        );
        assert_eq!(
            r.request(&pin, None, false, 5).await.action.as_deref(),
            Some("current")
        );
    }
}
