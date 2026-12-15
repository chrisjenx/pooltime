//! The agent's two loops: report this machine to the server, and run the commands it queues.
//! Server and network errors only back off; nothing here returns on them.

use std::collections::HashMap;
use std::future::Future;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant, SystemTime};

use anyhow::{anyhow, bail, Context};
use serde::Serialize;
use tokio::sync::Notify;
use tokio::task::JoinSet;

use super::cleanup::{self, Tracker};
use super::config::AgentConfig;
use super::ledger::{Claim, Ledger};
use super::profiles::ProfileSet;
use super::report::{self, Identity, Sent};
use crate::fleet::claude::{transcript, ClaudeCli, LoadSampler};
use crate::fleet::proto::{
    Command, CommandResult, Load, MachineReport, QueuedCommand, ACKS_HEADER, PROTOCOL_VERSION,
    VERSION_HEADER,
};
use crate::fleet::tls;

const POLL_WAIT_SECS: u64 = 25;
/// How long a changed session file waits for the rest of its save before the agent reports.
const WAKE_SETTLE: Duration = Duration::from_millis(50);
/// The shortest time between two reports a changed session file asks for.
const WAKE_GAP: Duration = Duration::from_millis(300);
const POLL_TIMEOUT: Duration = Duration::from_secs(40);
const CALL_TIMEOUT: Duration = Duration::from_secs(15);
const VERSION_REFRESH: Duration = Duration::from_secs(600);
const BACKOFF_START: Duration = Duration::from_secs(1);
const BACKOFF_MAX: Duration = Duration::from_secs(30);
/// Worktree state (git status per worktree) refresh; new worktrees are sized on discovery.
const WORKTREE_SCAN_EVERY: Duration = Duration::from_secs(120);
/// Full re-measure of every worktree's size (a disk walk).
const SIZE_EVERY: Duration = Duration::from_secs(30 * 60);
/// First automatic cleanup after the agent starts, so restarts don't postpone it forever.
const FIRST_CLEANUP_AFTER: Duration = Duration::from_secs(120);
const RESOURCE_TICK: Duration = Duration::from_secs(15);
/// How often shared Claude Code files are linked and synced (and the setting re-read).
pub const SHARE_EVERY: Duration = Duration::from_secs(3);
/// How long a session this agent started carries its dispatch's `client_ref` in reports.
const CLIENT_REF_FOR: Duration = Duration::from_secs(600);

/// The `client_ref` of each session this agent started lately, by profile and job id (job ids
/// are only unique within a profile).
#[derive(Default)]
struct ClientRefs(Mutex<HashMap<(String, String), (String, Instant)>>);

impl ClientRefs {
    fn add(&self, profile: &str, job_id: &str, client_ref: &str) {
        let mut m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        m.retain(|_, (_, at)| at.elapsed() < CLIENT_REF_FOR);
        m.insert(
            (profile.to_owned(), job_id.to_owned()),
            (client_ref.to_owned(), Instant::now()),
        );
    }

    /// Mark each listed session with its dispatch's ref while that is recent.
    fn apply(&self, sessions: &mut [crate::fleet::proto::SessionInfo]) {
        let m = self.0.lock().unwrap_or_else(|p| p.into_inner());
        for s in sessions {
            let key = (s.profile.clone().unwrap_or_default(), s.job_id.clone());
            if let Some((r, at)) = m.get(&key) {
                if at.elapsed() < CLIENT_REF_FOR {
                    s.client_ref = Some(r.clone());
                }
            }
        }
    }
}

/// The agent's own folder, beside its pinned certificate.
fn state_dir(cfg: &AgentConfig) -> PathBuf {
    cfg.cert
        .parent()
        .map_or_else(|| PathBuf::from("."), Path::to_path_buf)
}

struct Backoff(Duration);

impl Backoff {
    fn new() -> Backoff {
        Backoff(BACKOFF_START)
    }

    fn reset(&mut self) {
        self.0 = BACKOFF_START;
    }

    async fn wait(&mut self) {
        tokio::time::sleep(self.0).await;
        self.0 = (self.0 * 2).min(BACKOFF_MAX);
    }
}

#[derive(Clone)]
struct Link {
    http: reqwest::Client,
    server: String,
    token: String,
}

impl Link {
    fn new(cfg: &AgentConfig) -> anyhow::Result<Link> {
        Ok(Link {
            http: tls::client_for(cfg.trust, &cfg.cert)?,
            server: cfg.server.trim_end_matches('/').to_owned(),
            token: cfg.token.clone(),
        })
    }

    fn request(&self, method: reqwest::Method, path: &str) -> reqwest::RequestBuilder {
        self.http
            .request(method, format!("{}{path}", self.server))
            .header(VERSION_HEADER, PROTOCOL_VERSION.to_string())
            .bearer_auth(&self.token)
    }

    async fn send(
        &self,
        method: reqwest::Method,
        path: &str,
        body: Option<&impl Serialize>,
        timeout: Duration,
    ) -> anyhow::Result<reqwest::Response> {
        let mut req = self.request(method, path).timeout(timeout);
        if let Some(body) = body {
            req = req
                .header("content-type", "application/json")
                .body(serde_json::to_vec(body)?);
        }
        let resp = req.send().await?;
        if resp.status().is_success() {
            return Ok(resp);
        }
        bail!("server answered {}", resp.status())
    }
}

/// Run until `shutdown` completes.
pub async fn run(
    cfg: AgentConfig,
    cli: ClaudeCli,
    shutdown: impl Future<Output = ()>,
) -> anyhow::Result<()> {
    let link = Arc::new(Link::new(&cfg)?);
    let home = crate::config::home_dir().unwrap_or_default();
    let profiles = Arc::new(ProfileSet::new(&cfg, &cli, &home)?);
    let cli = profiles.default().cli.clone();
    let resend = Arc::new(Notify::new());
    let tracker = Mutex::new(Tracker::default());
    let refs = Arc::new(ClientRefs::default());
    let ledger = Arc::new(Ledger::new(&state_dir(&cfg)));
    ledger.prune(super::ledger::KEEP, SystemTime::now());
    tracing::info!(machine = %cfg.machine, server = %cfg.server, "agent running");
    tokio::select! {
        _ = shutdown => {}
        _ = report_loop(&cfg, &profiles, &link, &resend, &tracker, &refs) => {}
        _ = command_loop(&cfg, &profiles, &link, &resend, &refs, &ledger) => {}
        _ = resource_loop(&cfg, &cli, &tracker) => {}
        _ = share_loop(&cfg, &cli, &tracker) => {}
        _ = super::update::update_loop(cfg.auto_update) => {}
    }
    tracing::info!("agent stopped");
    Ok(())
}

async fn report_loop(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    link: &Link,
    resend: &Notify,
    tracker: &Mutex<Tracker>,
    refs: &ClientRefs,
) {
    let identity = Identity {
        host: hostname(&cfg.machine).await,
        user: std::env::var("USER").unwrap_or_default(),
    };
    let sampler = LoadSampler {
        custom_probe: cfg.custom_probe.clone(),
    };
    let mut version: Option<(Option<String>, Instant)> = None;
    let mut last: Option<Sent> = None;
    let mut backoff = Backoff::new();
    let mut failing = false;
    let cli = &profiles.default().cli;
    let jobs = cli.resolved_config_dir().join("jobs");
    let wake = Arc::new(Notify::new());
    let mut watch = None;
    loop {
        let pass = Instant::now();
        if watch.is_none() {
            watch = super::watch::start(&jobs, wake.clone());
        }
        if version
            .as_ref()
            .is_none_or(|(_, at)| at.elapsed() >= VERSION_REFRESH)
        {
            version = Some((claude_version(cli).await, Instant::now()));
        }
        let cc_version = version.as_ref().and_then(|(v, _)| v.clone());
        let listing = profiles.list().await;
        let listed = profiles.all().len() - listing.missing.len();
        // Nothing listed at all (every profile failed with nothing to fall back on): like a
        // failed listing before profiles, nothing is reported.
        let none = listed > 0 && listing.failed.len() == listed && listing.sessions.is_empty();
        match (!none).then_some(listing.sessions) {
            Some(mut sessions) => {
                refs.apply(&mut sessions);
                let resources = lock(tracker).resources(&sessions, &cfg.cleanup, SystemTime::now());
                let mut report = report::build(
                    cfg,
                    &identity,
                    cc_version,
                    Load::default(),
                    sessions,
                    resources,
                );
                // The load never makes a report due on its own, so it is only sampled to send.
                if report::due(last.as_ref(), &report, Instant::now()) {
                    report.load = sampler.sample().await;
                    match post_report(link, &report).await {
                        Ok(()) => {
                            if failing {
                                tracing::info!("server reachable again");
                            }
                            failing = false;
                            backoff.reset();
                            last = Some(Sent::new(report, Instant::now()));
                        }
                        Err(e) => {
                            if !failing {
                                tracing::warn!("report failed: {e:#}");
                            }
                            failing = true;
                            last = None;
                            backoff.wait().await;
                            continue;
                        }
                    }
                }
            }
            None => tracing::warn!("claude agents failed in every profile"),
        }
        tokio::select! {
            _ = tokio::time::sleep(cfg.report_every) => {}
            _ = resend.notified() => last = None,
            _ = wake.notified() => {
                // One save is often several file events; take them as one change, and a busy
                // session saving all the time costs at most a few listings a second.
                let gap = WAKE_GAP.saturating_sub(pass.elapsed());
                tokio::time::sleep(WAKE_SETTLE.max(gap)).await;
            }
        }
    }
}

/// Keep the shared Claude Code files linked and in step. Never returns.
async fn share_loop(cfg: &AgentConfig, cli: &ClaudeCli, tracker: &Mutex<Tracker>) {
    // The fleet dir, where the pinned certificate lives (or would, under system trust).
    let state_dir = state_dir(cfg);
    let make = |share: super::share::ShareConfig| {
        super::share::Sharer::new(
            share,
            cli.resolved_config_dir(),
            cfg.machine.clone(),
            &state_dir,
        )
        .map(|s| Arc::new(Mutex::new(s)))
    };
    let mut current = cfg.share.clone();
    let Some(mut sharer) = make(current.clone()) else {
        // Home paths are swapped for a marker in shared files; without a home there is nothing
        // to swap them for.
        tracing::warn!("share: HOME is not set; not sharing Claude Code files");
        return std::future::pending().await;
    };
    let mut reported: Option<(usize, usize, bool)> = None;
    let mut tried: std::collections::HashMap<String, Instant> = Default::default();
    loop {
        // `pooltime agent share` takes effect without a restart (`--off` stops linking at once).
        let dir = state_dir.clone();
        if let Ok(Ok(c)) = tokio::task::spawn_blocking(move || AgentConfig::load(&dir)).await {
            if c.share != current {
                if let Some(s) = make(c.share.clone()) {
                    sharer = s;
                }
                current = c.share;
            }
        }
        if !current.enabled() {
            tokio::time::sleep(SHARE_EVERY).await;
            continue;
        }
        let repos: Vec<super::share::SharedRepo> = cfg
            .all_repos()
            .into_values()
            .filter_map(|p| {
                let project = crate::fleet::claude::prs::origin_cached(&p)?;
                Some(super::share::SharedRepo {
                    path: PathBuf::from(p),
                    project,
                })
            })
            .collect();
        let s = sharer.clone();
        if let Ok(st) = tokio::task::spawn_blocking(move || {
            s.lock().unwrap_or_else(|p| p.into_inner()).tick(&repos)
        })
        .await
        {
            let now = (st.conflicts.len(), st.problems.len(), st.online);
            if reported != Some(now) {
                for p in st.problems.iter().chain(&st.conflicts) {
                    tracing::warn!("share: {p}");
                }
                if let Some(e) = &st.error {
                    tracing::warn!("share: {e}");
                }
                reported = Some(now);
            }
            let online = st.online;
            lock(tracker).set_share(st);
            if online {
                install_missing_plugins(cli, &mut tried).await;
            }
        }
        tokio::time::sleep(SHARE_EVERY).await;
    }
}

/// Install plugins the shared settings enable but this machine lacks, each at most hourly.
async fn install_missing_plugins(
    cli: &ClaudeCli,
    tried: &mut std::collections::HashMap<String, Instant>,
) {
    let dir = cli.resolved_config_dir();
    let missing = tokio::task::spawn_blocking(move || super::share::missing_plugins(&dir))
        .await
        .unwrap_or_default();
    for id in missing {
        if tried
            .get(&id)
            .is_some_and(|at| at.elapsed() < Duration::from_secs(3600))
        {
            continue;
        }
        tried.insert(id.clone(), Instant::now());
        match cli.run(&["plugin", "install", &id], None).await {
            Ok(_) => tracing::info!("share: installed plugin {id}"),
            Err(e) => tracing::warn!("share: installing plugin {id}: {e:#}"),
        }
    }
}

fn lock(tracker: &Mutex<Tracker>) -> std::sync::MutexGuard<'_, Tracker> {
    tracker.lock().unwrap_or_else(|p| p.into_inner())
}

/// Keep the tracker's worktree list and sizes current and run the automatic cleanup. Scans run
/// on blocking threads so a slow disk never delays a report.
async fn resource_loop(cfg: &AgentConfig, cli: &ClaudeCli, tracker: &Mutex<Tracker>) {
    let start = Instant::now();
    let mut next_scan = start;
    let mut next_size = start + SIZE_EVERY;
    let mut next_clean = start + FIRST_CLEANUP_AFTER;
    let clean_every = Duration::from_secs(cfg.cleanup.interval_minutes.max(1) * 60);
    loop {
        if Instant::now() >= next_scan {
            let (config_dir, all) = (cli.resolved_config_dir(), cfg.all_repos());
            let repos = cfg.repos.clone();
            let (commands, wts) = tokio::join!(
                tokio::task::spawn_blocking(move || {
                    crate::fleet::claude::commands::scan(&config_dir, &all)
                }),
                tokio::task::spawn_blocking(move || cleanup::scan(&repos)),
            );
            if let Ok(c) = commands {
                lock(tracker).set_commands(c);
            }
            if let Ok(wts) = wts {
                lock(tracker).set_worktrees(wts);
            }
            let full = Instant::now() >= next_size;
            let todo: Vec<_> = lock(tracker)
                .paths()
                .into_iter()
                .filter(|(_, sized)| full || !sized)
                .map(|(p, _)| p)
                .collect();
            if !todo.is_empty() {
                let measured = tokio::task::spawn_blocking(move || {
                    todo.into_iter()
                        .map(|p| {
                            let n = super::resources::dir_size(&p);
                            (p, n)
                        })
                        .collect::<Vec<_>>()
                })
                .await;
                if let Ok(sizes) = measured {
                    lock(tracker).set_sizes(sizes);
                }
            }
            if full {
                next_size = Instant::now() + SIZE_EVERY;
            }
            next_scan = Instant::now() + WORKTREE_SCAN_EVERY;
        }
        if cfg.cleanup.enabled && Instant::now() >= next_clean {
            let sizes = lock(tracker).sizes();
            let pass =
                cleanup::run_once(cfg.repos.clone(), cfg.cleanup.clone(), cli, sizes, false).await;
            for e in &pass.errors {
                tracing::warn!("cleanup: {e}");
            }
            if !pass.removed.is_empty() {
                let mut t = lock(tracker);
                for c in pass.removed {
                    t.record(c);
                }
                // Rescan now so removed worktrees leave the report with the cleanup log.
                next_scan = Instant::now();
            }
            next_clean = Instant::now() + clean_every;
            continue;
        }
        tokio::time::sleep(RESOURCE_TICK).await;
    }
}

async fn post_report(link: &Link, report: &MachineReport) -> anyhow::Result<()> {
    link.send(
        reqwest::Method::POST,
        "/fleet/v1/report",
        Some(report),
        CALL_TIMEOUT,
    )
    .await
    .map(drop)
}

async fn command_loop(
    cfg: &AgentConfig,
    profiles: &Arc<ProfileSet>,
    link: &Link,
    resend: &Arc<Notify>,
    refs: &Arc<ClientRefs>,
    ledger: &Arc<Ledger>,
) {
    let mut backoff = Backoff::new();
    let mut running = JoinSet::new();
    let mut inbox = super::inbox::Inbox::default();
    loop {
        while running.try_join_next().is_some() {}
        let path = format!("/fleet/v1/commands?{}", inbox.query(POLL_WAIT_SECS));
        let polled = async {
            let resp = link
                .send(reqwest::Method::GET, &path, None::<&()>, POLL_TIMEOUT)
                .await?;
            let server_acks = resp.headers().contains_key(ACKS_HEADER);
            let bytes = resp.bytes().await?;
            let cmds =
                serde_json::from_slice::<Vec<QueuedCommand>>(&bytes).context("decode commands")?;
            anyhow::Ok((cmds, server_acks))
        }
        .await;
        match polled {
            Ok((cmds, server_acks)) => {
                backoff.reset();
                for queued in inbox.accept(cmds, server_acks) {
                    let (profiles, cfg) = (profiles.clone(), cfg.clone());
                    let link = Link {
                        http: link.http.clone(),
                        server: link.server.clone(),
                        token: link.token.clone(),
                    };
                    let (resend, refs, ledger) = (resend.clone(), refs.clone(), ledger.clone());
                    running.spawn(async move {
                        let changes = changes_sessions(&queued.command);
                        execute(&cfg, &profiles, &link, queued, &refs, &ledger).await;
                        // Report the change now instead of on the next tick (a new session's
                        // answer already lists it, but its state comes from the reports).
                        if changes {
                            resend.notify_one();
                        }
                    });
                }
            }
            Err(e) => {
                // 409 means the server has no report of ours (it restarted): send one now.
                if e.to_string().contains("409") {
                    resend.notify_one();
                } else {
                    tracing::warn!("command poll failed: {e:#}");
                }
                backoff.wait().await;
            }
        }
    }
}

/// Concurrent transcript pages and file listings on this machine.
static HEAVY_READS: tokio::sync::Semaphore = tokio::sync::Semaphore::const_new(4);

/// How long a file read reuses the session list and a session's transcript path: an HTML page's
/// assets come in a burst, and each would otherwise run `claude agents --json --all`.
const FILE_LIST_TTL: Duration = Duration::from_secs(3);
const TRANSCRIPT_PATH_TTL: Duration = Duration::from_secs(60);
/// How long a session id without a transcript here is remembered as such.
const NO_TRANSCRIPT_TTL: Duration = Duration::from_secs(5);
/// By Claude config dir (and session id).
type FileSessions = HashMap<PathBuf, (Instant, Vec<crate::fleet::proto::SessionInfo>)>;
static FILE_SESSIONS: std::sync::LazyLock<Mutex<FileSessions>> =
    std::sync::LazyLock::new(Default::default);
type TranscriptPaths = HashMap<(PathBuf, String), (Instant, Option<PathBuf>)>;
static TRANSCRIPT_PATHS: std::sync::LazyLock<Mutex<TranscriptPaths>> =
    std::sync::LazyLock::new(Default::default);

/// The sessions this machine reports, as listed at most [`FILE_LIST_TTL`] ago.
async fn sessions_for_files(
    cli: &ClaudeCli,
) -> anyhow::Result<Vec<crate::fleet::proto::SessionInfo>> {
    let key = cli.resolved_config_dir();
    {
        let c = FILE_SESSIONS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, list)) = c.get(&key) {
            if at.elapsed() < FILE_LIST_TTL {
                return Ok(list.clone());
            }
        }
    }
    let list = cli.list_without_prs().await?;
    let mut c = FILE_SESSIONS.lock().unwrap_or_else(|p| p.into_inner());
    c.retain(|_, (at, _)| at.elapsed() < FILE_LIST_TTL);
    c.insert(key, (Instant::now(), list.clone()));
    Ok(list)
}

/// The transcript of `session_id`, as found at most [`TRANSCRIPT_PATH_TTL`] ago (while it is
/// still there), or `None` when this machine has none (remembered for [`NO_TRANSCRIPT_TTL`], so
/// an unknown id doesn't list the sessions on every request).
async fn transcript_for_files(cli: &ClaudeCli, session_id: &str) -> Option<PathBuf> {
    let key = (cli.resolved_config_dir(), session_id.to_owned());
    let fresh = |at: &Instant, path: &Option<PathBuf>| match path {
        Some(p) => at.elapsed() < TRANSCRIPT_PATH_TTL && p.is_file(),
        None => at.elapsed() < NO_TRANSCRIPT_TTL,
    };
    {
        let c = TRANSCRIPT_PATHS.lock().unwrap_or_else(|p| p.into_inner());
        if let Some((at, path)) = c.get(&key) {
            if fresh(at, path) {
                return path.clone();
            }
        }
    }
    let path = cli.transcript_file(session_id, None).await.ok();
    let mut c = TRANSCRIPT_PATHS.lock().unwrap_or_else(|p| p.into_inner());
    c.retain(|_, (at, path)| fresh(at, path));
    if c.len() < 256 {
        c.insert(key, (Instant::now(), path.clone()));
    }
    path
}

async fn execute(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    link: &Link,
    queued: QueuedCommand,
    refs: &ClientRefs,
    ledger: &Ledger,
) {
    // A dispatch or reply runs once even when handed out again after a restart, or to a second
    // agent process on this home; a finished one is answered again as before.
    let once = matches!(
        queued.command,
        Command::Dispatch { .. } | Command::Reply { .. } | Command::Rewind { dry_run: false, .. }
    );
    // A file create or read: too small to move off this thread.
    let claim = if once {
        ledger.claim(&queued.id)
    } else {
        Claim::Run
    };
    let result = match claim {
        Claim::Run => run_command(cfg, profiles, link, &queued, refs).await,
        Claim::Done(result) => {
            tracing::info!(command = %queued.id, "command already ran: sending its answer again");
            // After a restart the refs are gone: put this start's back on its session.
            if let (
                Command::Dispatch {
                    client_ref: Some(r),
                    ..
                },
                true,
                Some(job),
            ) = (&queued.command, result.ok, result.job_id.as_deref())
            {
                refs.add(dispatch_profile(profiles, &queued.command), job, r);
            }
            *result
        }
        Claim::Running => {
            tracing::info!(command = %queued.id, "command already running: not starting it again");
            return;
        }
        // Running it again could start a second session: say so instead.
        Claim::Interrupted => {
            tracing::warn!(command = %queued.id, "command was interrupted: not running it again");
            CommandResult::err(
                "it was interrupted (the agent stopped while running it): check the list \
                 before trying again",
            )
        }
    };
    if once {
        ledger.record(&queued.id, &result);
    }
    let path = format!("/fleet/v1/commands/{}/result", queued.id);
    if let Err(e) = link
        .send(reqwest::Method::POST, &path, Some(&result), CALL_TIMEOUT)
        .await
    {
        tracing::warn!("could not return result of {}: {e:#}", queued.id);
    }
}

async fn run_command(
    cfg: &AgentConfig,
    profiles: &ProfileSet,
    link: &Link,
    queued: &QueuedCommand,
    refs: &ClientRefs,
) -> CommandResult {
    let started = Instant::now();
    let cli = &profiles.default().cli;
    let result = match &queued.command {
        Command::TranscriptWatch {
            session_id,
            after,
            lease_secs,
        } => watch_transcript(cli, link, session_id, *after, *lease_secs).await,
        // File reads (transcript pages scan up to 16 MiB, file lists walk a tree) are limited to
        // a few at a time, however many views ask.
        command @ (Command::Transcript { .. }
        | Command::ReadFile {
            session_id: Some(_),
            ..
        }
        | Command::ListFiles { .. }
        | Command::RewindPoints { .. }
        | Command::Rewind { dry_run: true, .. }) => {
            let _permit = HEAVY_READS.acquire().await;
            handle(cfg, cli, command).await
        }
        command => handle(cfg, cli, command).await,
    };
    let mut result = match result {
        Ok(r) => r,
        Err(e) => CommandResult::err(format!("{e:#}")),
    };
    if let Command::Dispatch {
        client_ref: Some(r),
        ..
    } = &queued.command
    {
        if let (true, Some(job)) = (result.ok, result.job_id.as_deref()) {
            refs.add(dispatch_profile(profiles, &queued.command), job, r);
            if let Some(s) = &mut result.session {
                s.client_ref = Some(r.clone());
            }
        }
    }
    tracing::info!(
        command = %queued.id,
        kind = kind_of(&queued.command),
        target = %target_of(&queued.command),
        ok = result.ok,
        error = result.error.as_deref().unwrap_or(""),
        took_ms = started.elapsed().as_millis() as u64,
        "command done"
    );
    result
}

/// The profile a dispatch starts in: the one it names, else the default.
fn dispatch_profile<'a>(profiles: &'a ProfileSet, command: &'a Command) -> &'a str {
    match command {
        Command::Dispatch {
            profile: Some(p), ..
        } => p,
        _ => &profiles.default().id,
    }
}

/// Start (or extend) the live tail of a session's transcript; entries go to
/// `/fleet/v1/transcript/{session_id}` until the lease runs out.
async fn watch_transcript(
    cli: &ClaudeCli,
    link: &Link,
    session_id: &str,
    after: u64,
    lease_secs: u32,
) -> anyhow::Result<CommandResult> {
    if !super::tail::lease(session_id, lease_secs, Instant::now()) {
        return Ok(done(session_id));
    }
    let main = match cli.transcript_file(session_id, None).await {
        Ok(p) => p,
        Err(e) => {
            super::tail::release(session_id);
            return Err(e);
        }
    };
    let link = link.clone();
    let path = format!("/fleet/v1/transcript/{session_id}");
    let cursor = super::tail::Cursor::new(main, after);
    let tail = tokio::spawn(super::tail::run(
        session_id.to_owned(),
        cursor,
        move |push| {
            let (link, path) = (link.clone(), path.clone());
            async move {
                match link
                    .send(reqwest::Method::POST, &path, Some(&push), CALL_TIMEOUT)
                    .await
                {
                    Ok(_) => true,
                    Err(e) => {
                        tracing::debug!("transcript push failed: {e:#}");
                        false
                    }
                }
            }
        },
    ));
    // A tail that dies (a panic) gives its lease up, so the next renewal starts a new one.
    let sid = session_id.to_owned();
    tokio::spawn(async move {
        if tail.await.is_err() {
            super::tail::release(&sid);
        }
    });
    Ok(done(session_id))
}

async fn handle(
    cfg: &AgentConfig,
    cli: &ClaudeCli,
    command: &Command,
) -> anyhow::Result<CommandResult> {
    match command {
        Command::Dispatch {
            repo,
            name,
            prompt,
            subdir,
            images,
            model,
            ..
        } => {
            let repos = cfg.all_repos();
            let dir = repos
                .get(repo)
                .ok_or_else(|| anyhow!("unknown repo {repo} on {}", cfg.machine))?;
            if !Path::new(dir).is_dir() {
                bail!("repo {repo} is not at {dir} on {}", cfg.machine);
            }
            let dir = start_dir(Path::new(dir), subdir.as_deref()).ok_or_else(|| {
                anyhow!(
                    "no folder {repo}/{} on {}",
                    subdir.as_deref().unwrap_or(""),
                    cfg.machine
                )
            })?;
            let prompt = super::images::attach(&super::images::dir(), prompt, images)?;
            let d = cli
                .dispatch_with_model(&dir, name, &prompt, model.as_deref())
                .await?;
            Ok(CommandResult {
                ok: true,
                job_id: Some(d.job_id),
                session_id: Some(d.session_id),
                session: d.session,
                ..Default::default()
            })
        }
        Command::Stop { session_id } => {
            cli.stop_session(session_id).await?;
            Ok(done(session_id))
        }
        Command::Remove { session_id } => {
            cli.remove_session(session_id).await?;
            Ok(done(session_id))
        }
        Command::Pin { session_id, pinned } => {
            cli.pin_session(session_id, *pinned).await?;
            Ok(done(session_id))
        }
        Command::Rename { session_id, name } => {
            cli.rename_session(session_id, name).await?;
            Ok(done(session_id))
        }
        Command::SetOrder { session_id, order } => {
            cli.set_session_order(session_id, *order).await?;
            Ok(done(session_id))
        }
        Command::Reply {
            session_id,
            text,
            images,
        } => {
            let text = super::images::attach(&super::images::dir(), text, images)?;
            cli.reply_session(session_id, &text).await?;
            Ok(done(session_id))
        }
        Command::MovePin { session_id, to } => {
            cli.move_pin(session_id, *to).await?;
            Ok(done(session_id))
        }
        Command::ReadFile { path, session_id } => {
            let mut roots = super::files::roots(cfg);
            let mut folders: Vec<String> = Vec::new();
            // The session the view reads: its folders (for relative references) and transcript.
            let session_id = session_id.as_deref().filter(|s| !s.is_empty());
            let mut session_folders: Vec<String> = Vec::new();
            let config_dir = cli.resolved_config_dir();
            let protected = vec![
                crate::config::Paths::resolve().home,
                state_dir(cfg),
                config_dir.clone(),
            ];
            // Plus the job folders of the sessions this machine reports now, and the git work
            // trees of those still running (`--all` also lists finished ones; a finished
            // session's folder is still readable when it is in a configured repo). An agent runs
            // sessions in one Claude config dir; `job_roots` takes the dir, so more would each
            // add their own.
            match sessions_for_files(cli).await {
                Ok(sessions) => {
                    roots.extend(super::files::job_roots(
                        &config_dir,
                        sessions.iter().map(|s| s.job_id.as_str()),
                    ));
                    if let Some(sid) = session_id {
                        session_folders = sessions
                            .iter()
                            .filter(|s| s.session_id == sid)
                            .flat_map(|s| [s.cwd.clone(), s.project_dir.clone()])
                            .collect();
                    }
                    folders = sessions
                        .iter()
                        .filter(|s| {
                            matches!(
                                s.state,
                                crate::fleet::proto::SessionState::Working
                                    | crate::fleet::proto::SessionState::Blocked
                            )
                        })
                        .flat_map(|s| [s.cwd.clone(), s.project_dir.clone()])
                        .collect();
                }
                Err(e) => tracing::warn!("claude agents failed: {e:#}"),
            }
            // An unknown session (or one without a transcript here) names nothing.
            let transcript = match session_id {
                Some(sid) => transcript_for_files(cli, sid).await,
                None => None,
            };
            let with_session = session_id.is_some();
            let repos = super::files::repo_roots(cfg);
            let path = path.clone();
            let bytes = tokio::task::spawn_blocking(move || {
                let home = crate::config::home_dir();
                roots.extend(super::files::session_roots(
                    folders.iter().map(String::as_str),
                    home.as_deref(),
                    &repos,
                    &protected,
                    super::files::git_toplevel,
                ));
                let refs = with_session.then(|| match &transcript {
                    Some(t) => crate::fleet::claude::refs::SessionRefs::of(
                        t,
                        &session_folders,
                        home.as_deref(),
                    ),
                    None => crate::fleet::claude::refs::SessionRefs::none(),
                });
                let session = refs.as_ref().map(|refs| super::files::SessionFiles {
                    refs,
                    protected: &protected,
                });
                super::files::read_for(&roots, &path, session.as_ref())
            })
            .await?
            .map_err(anyhow::Error::msg)?;
            use base64::Engine;
            Ok(CommandResult {
                ok: true,
                data: Some(base64::engine::general_purpose::STANDARD.encode(bytes)),
                ..Default::default()
            })
        }
        Command::Peek { session_id, tools } => {
            let tools = tools.map_or(crate::fleet::claude::peek::DEFAULT_TOOLS, |t| t as usize);
            let mut peek = cli.peek(session_id, tools).await?;
            peek.machine = cfg.machine.clone();
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                peek: Some(peek),
                ..Default::default()
            })
        }
        Command::Transcript {
            session_id,
            before,
            after,
            limit,
            agent_id,
        } => {
            let path = cli.transcript_file(session_id, agent_id.as_deref()).await?;
            let (before, after, limit, agent) = (*before, *after, *limit, agent_id.clone());
            let page = tokio::task::spawn_blocking(move || match after {
                Some(a) => transcript::page_after(&path, a, limit, agent.as_deref()),
                None => transcript::page_before(&path, before, limit, agent.as_deref()),
            })
            .await??;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                transcript: Some(page),
                ..Default::default()
            })
        }
        Command::TranscriptWatch { .. } => bail!("transcript watches run in execute"),
        Command::ListFiles { dir, query } => {
            let roots = super::files::roots(cfg);
            let (dir, query) = (dir.clone(), query.clone());
            let files =
                tokio::task::spawn_blocking(move || super::files::list(&roots, &dir, &query))
                    .await?
                    .map_err(anyhow::Error::msg)?;
            Ok(CommandResult {
                ok: true,
                files: Some(files),
                ..Default::default()
            })
        }
        Command::Rewind {
            session_id,
            message_uuid,
            mode,
            force,
            dry_run,
        } => {
            let mode = serde_json::from_value(serde_json::Value::String(mode.clone()))
                .map_err(|_| anyhow!("unknown rewind mode {mode:?}"))?;
            let req = crate::fleet::rewind::RewindRequest {
                message_uuid: message_uuid.clone(),
                mode,
                force: *force,
                dry_run: *dry_run,
            };
            let out = cli.rewind(session_id, &req, &cfg.rewind.gate()).await?;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                rewind: Some(out),
                ..Default::default()
            })
        }
        Command::RewindPoints { session_id } => {
            let points = cli.rewind_points(session_id, &cfg.rewind.gate()).await?;
            Ok(CommandResult {
                ok: true,
                session_id: Some(session_id.clone()),
                rewind_points: Some(points),
                ..Default::default()
            })
        }
        Command::Unsupported => Ok(CommandResult::err(
            "this agent does not know that command; update pooltime on this machine",
        )),
    }
}

/// Whether the command changes what the next report says about sessions.
fn changes_sessions(command: &Command) -> bool {
    !matches!(
        command,
        Command::ReadFile { .. }
            | Command::Peek { .. }
            | Command::Transcript { .. }
            | Command::TranscriptWatch { .. }
            | Command::ListFiles { .. }
            | Command::RewindPoints { .. }
            | Command::Rewind { dry_run: true, .. }
            | Command::Unsupported
    )
}

fn kind_of(command: &Command) -> &'static str {
    match command {
        Command::Dispatch { .. } => "dispatch",
        Command::Stop { .. } => "stop",
        Command::Remove { .. } => "remove",
        Command::Pin { .. } => "pin",
        Command::Rename { .. } => "rename",
        Command::SetOrder { .. } => "set_order",
        Command::Reply { .. } => "reply",
        Command::MovePin { .. } => "move_pin",
        Command::ReadFile { .. } => "read_file",
        Command::Peek { .. } => "peek",
        Command::Transcript { .. } => "transcript",
        Command::TranscriptWatch { .. } => "transcript_watch",
        Command::ListFiles { .. } => "list_files",
        Command::Rewind { .. } => "rewind",
        Command::RewindPoints { .. } => "rewind_points",
        Command::Unsupported => "unsupported",
    }
}

/// The repo folder, or the folder `subdir` inside it when that exists and stays inside.
fn start_dir(repo: &Path, subdir: Option<&str>) -> Option<std::path::PathBuf> {
    let Some(sub) = subdir.filter(|s| !s.is_empty()) else {
        return Some(repo.to_path_buf());
    };
    let rel = Path::new(sub);
    let plain = rel
        .components()
        .all(|c| matches!(c, std::path::Component::Normal(_)));
    let dir = repo.join(rel);
    (plain && dir.is_dir()).then_some(dir)
}

/// The session id, the repo for a dispatch, or the file.
fn target_of(command: &Command) -> &str {
    match command {
        Command::Dispatch { repo, .. } => repo,
        Command::ReadFile { path, .. } => path,
        Command::ListFiles { dir, .. } => dir,
        Command::Stop { session_id }
        | Command::Remove { session_id }
        | Command::Pin { session_id, .. }
        | Command::Rename { session_id, .. }
        | Command::SetOrder { session_id, .. }
        | Command::Reply { session_id, .. }
        | Command::MovePin { session_id, .. }
        | Command::Peek { session_id, .. }
        | Command::Transcript { session_id, .. }
        | Command::TranscriptWatch { session_id, .. }
        | Command::Rewind { session_id, .. }
        | Command::RewindPoints { session_id } => session_id,
        Command::Unsupported => "",
    }
}

fn done(session_id: &str) -> CommandResult {
    CommandResult {
        ok: true,
        session_id: Some(session_id.to_owned()),
        ..Default::default()
    }
}

async fn claude_version(cli: &ClaudeCli) -> Option<String> {
    let out = cli.run(&["--version"], None).await.ok()?;
    parse_version(&out)
}

/// `2.1.333 (Claude Code)` → `2.1.333`.
pub(crate) fn parse_version(out: &str) -> Option<String> {
    let first = out.lines().next()?.trim();
    let first = first.strip_suffix(" (Claude Code)").unwrap_or(first).trim();
    (!first.is_empty()).then(|| first.to_owned())
}

async fn hostname(fallback: &str) -> String {
    match tokio::process::Command::new("hostname").output().await {
        Ok(o) if o.status.success() => {
            let h = String::from_utf8_lossy(&o.stdout).trim().to_owned();
            if h.is_empty() {
                fallback.to_owned()
            } else {
                h
            }
        }
        _ => fallback.to_owned(),
    }
}

#[cfg(test)]
mod tests {
    use super::{parse_version, start_dir};

    #[test]
    fn a_dispatch_starts_in_a_subfolder_only_inside_the_repo() {
        let repo = tempfile::tempdir().unwrap();
        std::fs::create_dir_all(repo.path().join("backend/src")).unwrap();
        let r = repo.path();
        assert_eq!(start_dir(r, None).unwrap(), r);
        assert_eq!(start_dir(r, Some("")).unwrap(), r);
        assert_eq!(
            start_dir(r, Some("backend/src")).unwrap(),
            r.join("backend/src")
        );
        for bad in ["missing", "../", "backend/../..", "/etc"] {
            assert_eq!(start_dir(r, Some(bad)), None, "{bad}");
        }
    }
    #[test]
    fn version_drops_the_product_suffix() {
        assert_eq!(
            parse_version("2.1.333 (Claude Code)\n").as_deref(),
            Some("2.1.333")
        );
        assert_eq!(parse_version("2.1.333").as_deref(), Some("2.1.333"));
        assert_eq!(parse_version(" \n"), None);
    }
}
