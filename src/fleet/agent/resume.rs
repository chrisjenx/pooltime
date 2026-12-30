//! Sessions go on with what they were doing once their machine is back, after a reboot, a power
//! cut or a crash (`docs/fleet.md`, "After a reboot or a power cut").
//!
//! With each listing the agent writes down what every session with a process is at ([`was`]).
//! When it starts and finds those processes gone, it decides once, for each session, whether it
//! goes on, only gets its schedules back, or is left, and why. That is kept too ([`Restart`]), so a
//! second power cut in the middle goes on from there. Then they go one by one, once the fleet
//! server answers.
//!
//! No session is started twice: a message goes the way of a reply, under the session's lock, and
//! into the process it has if it has one by then. It is noted before it goes; when the agent ended
//! in between, the session's conversation says whether it arrived.

pub mod comes_back;
pub mod due;
pub mod note;
pub mod was;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::profiles::{ProfileCli, ProfileSet};
use crate::fleet::claude::{actions::REPLY_QUEUED, board, lock, state};
use crate::fleet::proto::{SessionInfo, SessionState};
use crate::util::now_ms;
use was::{Running, Was, What};

/// What runs, in the agent's folder.
const RUNNING: &str = "running.json";
/// What came of the last restart, beside it.
const RESUMES: &str = "resumes.json";
/// How often a session is tried, in all.
const TRIES: usize = 3;
/// A process that is gone is remembered for this long as one that was cut off.
const GONE_FOR: u64 = 3 * 60_000;
/// The longest reason kept.
const MAX_WHY: usize = 200;

#[derive(Clone, Copy, Debug)]
pub struct Timing {
    /// Between two sessions.
    pub gap: Duration,
    /// Between two looks at what is due.
    pub look: Duration,
    /// How often the record is written when nothing changed: its time is about when the machine
    /// went down.
    pub beat: Duration,
    /// How long a session has to run after its resume before that counts as one that worked.
    pub settle: Duration,
    /// How long its process has to be gone before it counts as ended: Claude Code starts one that
    /// crashed again by itself.
    pub ended: Duration,
    /// Before the next try.
    pub again: Duration,
}

impl Default for Timing {
    fn default() -> Self {
        Timing {
            gap: Duration::from_secs(5),
            look: Duration::from_secs(5),
            beat: Duration::from_secs(20),
            settle: Duration::from_secs(15 * 60),
            ended: Duration::from_secs(60),
            again: Duration::from_secs(60),
        }
    }
}

/// How far a session's resume is.
#[derive(Clone, Copy, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Step {
    Waiting,
    /// The message goes now, or went when the agent ended.
    Sending,
    /// It got its message.
    Resumed,
    /// Started without one, for its schedules.
    Started,
    /// Left as it is.
    Left,
    GaveUp,
}

/// One session after a restart.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    pub session: String,
    #[serde(flatten)]
    pub was: Was,
    /// When its machine went down (Unix ms). An earlier one than the restart's where it hadn't
    /// been resumed yet when the machine went down again.
    pub down: u64,
    pub step: Step,
    /// Why it was left, given up or tried again.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<String>,
    /// When it was started (Unix ms), since it last worked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tries: Vec<u64>,
    /// It ran for long enough after that.
    #[serde(default, skip_serializing_if = "std::ops::Not::not")]
    pub settled: bool,
    /// Not before (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<u64>,
}

impl Resume {
    fn open(&self) -> bool {
        matches!(self.step, Step::Waiting | Step::Sending)
    }

    fn runs(&self) -> bool {
        matches!(self.step, Step::Resumed | Step::Started)
    }

    fn end(&mut self, step: Step, why: impl Into<String>) {
        self.step = step;
        self.why = Some(why.into().chars().take(MAX_WHY).collect());
    }
}

/// The machine's last restart, or the last time its sessions all lost their processes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Restart {
    pub down: u64,
    pub up: u64,
    pub sessions: Vec<Resume>,
}

impl Restart {
    /// `None`: there was none, or it can't be read.
    pub fn load(state_dir: &Path) -> Option<Restart> {
        read(&state_dir.join(RESUMES))
    }

    /// `30 Dec 00:06:22, back at 30 Dec 00:13:06: 5 went on, 1 started for its schedule, 3 left (2 idle,
    /// 1 stopped)`.
    pub fn summary(&self) -> String {
        let count = |s: &[Step]| self.sessions.iter().filter(|r| s.contains(&r.step)).count();
        let mut parts = Vec::new();
        for (steps, words) in [
            (&[Step::Resumed][..], "went on"),
            (&[Step::Started], "started for a schedule"),
            (&[Step::Waiting, Step::Sending], "still to come"),
            (&[Step::GaveUp], "given up"),
        ] {
            let n = count(steps);
            if n > 0 {
                parts.push(format!("{n} {words}"));
            }
        }
        let mut why: std::collections::BTreeMap<&str, usize> = Default::default();
        for r in self.sessions.iter().filter(|r| r.step == Step::Left) {
            *why.entry(r.why.as_deref().unwrap_or("?")).or_default() += 1;
        }
        if !why.is_empty() {
            let all: Vec<String> = why.iter().map(|(w, n)| format!("{n} {w}")).collect();
            parts.push(format!(
                "{} left ({})",
                count(&[Step::Left]),
                all.join(", ")
            ));
        }
        if parts.is_empty() {
            parts.push("no session ran".into());
        }
        format!(
            "{}, back at {}: {}",
            note::when(self.down),
            note::when(self.up),
            parts.join(", ")
        )
    }
}

/// A session whose process was there at the last look before this agent.
struct Found {
    session: String,
    was: Was,
    /// It was stopped on purpose.
    stopped: bool,
    /// Its job is still here.
    there: bool,
    /// An assistant with a board of its own: its keeper starts it (`assistant keep`), and two would start
    /// it twice.
    kept: bool,
    down: u64,
    tries: Vec<u64>,
}

#[derive(Default)]
struct Inner {
    /// Until it is decided what goes on: nothing is written over before.
    found: Option<Vec<Found>>,
    /// The machine went down since, by its boot id.
    rebooted: bool,
    down: u64,
    running: Running,
    written: u64,
    restart: Option<Restart>,
    /// The fleet server answered.
    reached: bool,
    /// Each session as last listed: its process and state.
    rows: HashMap<String, (Option<u32>, SessionState)>,
    /// Since when a resumed session has no process.
    gone: HashMap<String, Instant>,
}

pub struct Resumer {
    dir: PathBuf,
    machine: String,
    on: bool,
    timing: Timing,
    boot: String,
    /// When the machine came up, or, where only the sessions had ended, this agent (Unix ms).
    up: u64,
    started: Instant,
    /// The profiles whose Claude Code service was there when this agent started.
    served: tokio::sync::OnceCell<Vec<String>>,
    inner: Mutex<Inner>,
}

fn read<T: serde::de::DeserializeOwned>(path: &Path) -> Option<T> {
    let bytes = std::fs::read(path).ok()?;
    match serde_json::from_slice(&bytes) {
        Ok(v) => Some(v),
        Err(e) => {
            tracing::warn!("{}: {e}", path.display());
            None
        }
    }
}

/// This boot of the machine, and when it was (Unix ms).
#[cfg(target_os = "macos")]
pub fn this_boot() -> (String, Option<u64>) {
    let get = |name: &std::ffi::CStr, into: *mut libc::c_void, mut len: usize| {
        // SAFETY: the name is NUL-terminated; `into`/`len` describe a writable buffer of the caller's.
        let rc =
            unsafe { libc::sysctlbyname(name.as_ptr(), into, &mut len, std::ptr::null_mut(), 0) };
        (rc == 0).then_some(len)
    };
    let mut id = [0u8; 64];
    let len = get(c"kern.bootsessionuuid", id.as_mut_ptr().cast(), id.len()).unwrap_or(0);
    let id = String::from_utf8_lossy(&id[..len.min(id.len())]);
    let id = id.trim_end_matches('\0').to_owned();
    let mut at = libc::timeval {
        tv_sec: 0,
        tv_usec: 0,
    };
    let size = std::mem::size_of::<libc::timeval>();
    let at = get(
        c"kern.boottime",
        (&mut at as *mut libc::timeval).cast(),
        size,
    )
    .map(|_| at.tv_sec as u64 * 1000);
    (id, at)
}

#[cfg(not(target_os = "macos"))]
pub fn this_boot() -> (String, Option<u64>) {
    let id = std::fs::read_to_string("/proc/sys/kernel/random/boot_id").unwrap_or_default();
    let stat = std::fs::read_to_string("/proc/stat").unwrap_or_default();
    let at = stat.lines().find_map(|l| l.strip_prefix("btime "));
    let at = at.and_then(|s| s.trim().parse::<u64>().ok());
    (id.trim().to_owned(), at.map(|s| s * 1000))
}

impl Resumer {
    /// Read what ran before, at the agent's start: before anything starts Claude Code's service,
    /// which clears what its files say of it. Blocking.
    pub fn start(
        state_dir: &Path,
        machine: &str,
        on: bool,
        profiles: &ProfileSet,
        timing: Timing,
    ) -> Arc<Resumer> {
        let (boot, booted) = this_boot();
        let restart = Restart::load(state_dir);
        let mut inner = Inner::default();
        let mut up = now_ms();
        let before: Option<Running> = read(&state_dir.join(RUNNING));
        if let Some(before) = before.filter(|_| on) {
            inner.rebooted = before.boot != boot;
            up = booted
                .filter(|_| inner.rebooted)
                .unwrap_or(up)
                .max(before.at);
            let found = find(&before, restart.as_ref(), profiles, timing);
            // It wrote for as long as the machine was up; the sessions may have for a moment more.
            inner.down = before.at;
            inner.found = Some(found);
            inner.running = before;
        }
        if !on {
            // Off: what is written there would be old by the time it is on again.
            let _ = std::fs::remove_file(state_dir.join(RUNNING));
        }
        inner.restart = restart;
        Arc::new(Resumer {
            dir: state_dir.to_owned(),
            machine: machine.to_owned(),
            on,
            timing,
            boot,
            up,
            started: Instant::now(),
            served: Default::default(),
            inner: Mutex::new(inner),
        })
    }

    fn inner(&self) -> MutexGuard<'_, Inner> {
        self.inner.lock().unwrap_or_else(PoisonError::into_inner)
    }

    fn save(&self, inner: &Inner) {
        if let Some(r) = &inner.restart {
            write(&self.dir.join(RESUMES), r);
        }
    }

    /// The fleet server answers, so the network is there.
    pub fn reached(&self) {
        self.inner().reached = true;
    }

    /// With each listing: `sessions` of all profiles, but for those in `failed`, whose rows are old.
    /// Blocking.
    pub fn look(&self, profiles: &ProfileSet, sessions: &[SessionInfo], failed: &[String]) {
        if !self.on {
            return;
        }
        let default = &profiles.default().id;
        let of = |s: &SessionInfo| s.profile.clone().unwrap_or_else(|| default.clone());
        let mut inner = self.inner();
        inner.rows = (sessions.iter())
            .map(|s| (s.session_id.clone(), (s.pid, s.state)))
            .collect();
        if inner.found.is_some() && !self.decide(&mut inner, failed) {
            return;
        }
        let now = now_ms();
        let mut running = Running {
            boot: self.boot.clone(),
            at: now,
            sessions: Default::default(),
        };
        for (id, was) in &inner.running.sessions {
            if failed.contains(&was.profile) {
                running.sessions.insert(id.clone(), was.clone());
            }
        }
        for s in sessions {
            let profile = of(s);
            let Some(p) = profiles
                .get(&profile)
                .filter(|_| !failed.contains(&profile))
            else {
                continue;
            };
            let job = state::read(&p.dir, &s.job_id);
            let Some(pid) = s.pid else {
                // Ended just now, and not on purpose.
                let had = inner.running.sessions.get(&s.session_id);
                let cut = had.filter(|w| {
                    let over = job.as_ref().and_then(|j| j.state.as_deref());
                    over != Some("stopped") && now.saturating_sub(w.gone.unwrap_or(now)) < GONE_FOR
                });
                if let Some(w) = cut {
                    let gone = w.gone.or(Some(now));
                    let w = Was { gone, ..w.clone() };
                    running.sessions.insert(s.session_id.clone(), w);
                }
                continue;
            };
            let was = Was {
                profile,
                job: s.job_id.clone(),
                name: s.name.clone(),
                cwd: s.cwd.clone(),
                pid,
                what: was::now(s, job.as_ref()),
                needs: s.needs.clone(),
                gone: None,
            };
            running.sessions.insert(s.session_id.clone(), was);
        }
        let same = running.sessions == inner.running.sessions && running.boot == inner.running.boot;
        let beat = now.saturating_sub(inner.written) >= self.timing.beat.as_millis() as u64;
        inner.running = running;
        if !same || beat {
            inner.written = now;
            write(&self.dir.join(RUNNING), &inner.running);
        }
        self.check(&mut inner);
    }

    /// Decide what becomes of each session that ran before. `false`: not yet, as a profile with one of them
    /// could not be listed.
    fn decide(&self, inner: &mut Inner, failed: &[String]) -> bool {
        let waits = (inner.found.iter().flatten()).any(|f| failed.contains(&f.was.profile));
        if waits && self.started.elapsed() < Duration::from_secs(5 * 60) {
            return false;
        }
        let found = inner.found.take().unwrap_or_default();
        let old = inner.restart.take().unwrap_or_default();
        let mut all: Vec<Resume> = Vec::new();
        for f in found {
            let row = inner.rows.get(&f.session).copied();
            let pid = row.and_then(|(pid, _)| pid);
            if pid.is_some() && !inner.rebooted {
                // Only the agent was away: it runs, or something started it again.
                continue;
            }
            all.push(judge(f, row.is_some()));
        }
        let goes_on = all.iter().any(|r| r.step != Step::Left);
        let mut next = match inner.rebooted || (goes_on && !old.sessions.iter().any(Resume::open)) {
            true => Restart {
                down: inner.down,
                up: self.up,
                sessions: Vec::new(),
            },
            // The agent alone started again: it goes on where it was.
            false if !goes_on => {
                inner.restart = (old != Restart::default()).then_some(old);
                return true;
            }
            false => old.clone(),
        };
        next.sessions
            .retain(|o| !all.iter().any(|r| r.session == o.session));
        next.sessions.append(&mut all);
        next.sessions.sort_by_key(|r| r.was.what);
        let count = |s: Step| next.sessions.iter().filter(|r| r.step == s).count();
        tracing::info!(
            rebooted = inner.rebooted,
            resume = count(Step::Waiting),
            left = count(Step::Left),
            gave_up = count(Step::GaveUp),
            "sessions had lost their processes"
        );
        inner.restart = Some(next);
        self.save(inner);
        true
    }

    /// Of the sessions resumed: those that ran for long enough worked, and one whose process is gone
    /// again is tried again.
    fn check(&self, inner: &mut Inner) {
        let now = now_ms();
        let Inner {
            restart,
            rows,
            gone,
            ..
        } = inner;
        let mut changed = false;
        for r in restart.iter_mut().flat_map(|r| &mut r.sessions) {
            if !r.runs() || r.settled {
                continue;
            }
            // A long conversation may take a while to come up.
            if lock::is_restarting(&r.session) {
                gone.remove(&r.session);
                continue;
            }
            let last = r.tries.last().copied().unwrap_or(now);
            let over = match rows.get(&r.session) {
                None | Some((_, SessionState::Stopped | SessionState::Done)) => true,
                Some((Some(_), _)) => {
                    gone.remove(&r.session);
                    now.saturating_sub(last) >= self.timing.settle.as_millis() as u64
                }
                Some((None, _)) => {
                    let since = *gone.entry(r.session.clone()).or_insert_with(Instant::now);
                    if since.elapsed() < self.timing.ended {
                        continue;
                    }
                    gone.remove(&r.session);
                    changed = true;
                    if r.tries.len() >= TRIES {
                        r.end(
                            Step::GaveUp,
                            format!("its process ended after each of {TRIES} starts"),
                        );
                    } else {
                        r.end(Step::Waiting, "its process ended again");
                    }
                    continue;
                }
            };
            if over {
                (r.settled, changed) = (true, true);
            }
        }
        if changed {
            self.save(inner);
        }
    }

    /// Resume what waits, one by one. Never ends.
    pub async fn drive(&self, profiles: &ProfileSet) {
        if !self.on {
            return std::future::pending().await;
        }
        loop {
            tokio::time::sleep(self.timing.look).await;
            while let Some((r, up)) = self.next() {
                if let Some(done) = self.one(profiles, r, up).await {
                    self.came_to(done);
                }
                tokio::time::sleep(self.timing.gap).await;
            }
        }
    }

    fn came_to(&self, done: Resume) {
        tracing::info!(session = %done.session, was = ?done.was.what, step = ?done.step, why = done.why.as_deref().unwrap_or(""), "session after a restart");
        self.put(done);
    }

    fn put(&self, r: Resume) {
        let mut inner = self.inner();
        let mut all = inner.restart.iter_mut().flat_map(|r| &mut r.sessions);
        if let Some(slot) = all.find(|o| o.session == r.session) {
            *slot = r;
        }
        self.save(&inner);
    }

    /// The next one that is due, and when its machine came up.
    fn next(&self) -> Option<(Resume, u64)> {
        let inner = self.inner();
        if !inner.reached || inner.found.is_some() {
            return None;
        }
        let now = now_ms();
        let restart = inner.restart.as_ref()?;
        let due = |r: &&Resume| r.open() && r.later.is_none_or(|at| at <= now);
        let first = restart.sessions.iter().find(due)?;
        Some((first.clone(), restart.up))
    }

    /// Note that the message goes now, before it does.
    fn claim(&self, r: &mut Resume) {
        r.step = Step::Sending;
        r.tries.push(now_ms());
        self.put(r.clone());
    }

    /// Resume one, or find that it has no need of it.
    async fn one(&self, profiles: &ProfileSet, mut r: Resume, up: u64) -> Option<Resume> {
        let Some(p) = profiles.get(&r.was.profile) else {
            r.end(Step::Left, "its profile is not served here any more");
            return Some(r);
        };
        let later = |mut r: Resume, why: &str| {
            r.later = Some(now_ms() + self.timing.again.as_millis() as u64);
            r.why = Some(why.to_owned());
            Some(r)
        };
        if let Some(to) = lock::moving_to(&r.session) {
            return later(r, &format!("it is moving to {to}"));
        }
        let (dir, job) = (p.dir.clone(), r.was.job.clone());
        let file = tokio::task::spawn_blocking(move || state::read(&dir, &job)).await;
        match file.ok().flatten() {
            None => {
                r.end(Step::Left, "removed, or moved to another machine");
                return Some(r);
            }
            Some(j) if j.state.as_deref() == Some("stopped") => {
                r.end(Step::Left, "stopped");
                return Some(r);
            }
            Some(_) => {}
        }
        if !Path::new(&r.was.cwd).is_dir() {
            r.end(Step::Left, "its folder is gone");
            return Some(r);
        }
        let (row, running) = match p.cli.session_row(&r.session).await {
            Ok(found) => found,
            Err(e) => {
                tracing::debug!(session = %r.session, "not looked at now: {e:#}");
                return later(r, "Claude Code didn't list it");
            }
        };
        let came = self.rebooted_or_later(r.tries.last().copied());
        if running && !came {
            // Something else started it again meanwhile, and the machine never went down.
            r.end(Step::Resumed, "it was started again by something else");
            return Some(r);
        }
        let served = self.served.get_or_init(|| served(profiles, &r)).await;
        let young = self.started.elapsed() < self.timing.ended;
        if !running && !came && young && served.contains(&p.id) {
            // That service starts one that crashed again by itself.
            return later(r, "Claude Code may start it again itself");
        }
        let to = row.started_at.filter(|_| running).unwrap_or_else(now_ms);
        let seen = self.look_at(p, &r, up, to).await?;
        if running && seen.brought_back {
            r.end(Step::Resumed, "Claude Code started it again itself");
            return Some(r);
        }
        if seen.told && running {
            r.step = Step::Resumed;
            return Some(r);
        }
        if r.tries.len() >= TRIES {
            let why = r.why.take().unwrap_or_default();
            r.end(Step::GaveUp, format!("tried {TRIES} times: {why}"));
            return Some(r);
        }
        // Its schedules come back with it; there is nothing to say.
        let silent = seen.told || (r.was.what == What::Schedule && !seen.missed);
        self.claim(&mut r);
        let done = match (silent, running) {
            (true, true) => Ok(()),
            (true, false) => start(p, &r.session).await,
            // Into the process it has, unless it asks its user something by now.
            (false, true) => {
                p.cli
                    .reply_to_dialog(&r.session, &seen.text, Some(""))
                    .await
            }
            (false, false) => p.cli.reply_session(&r.session, &seen.text).await,
        };
        r.later = None;
        match done {
            Ok(()) => {
                r.step = match silent && !seen.told {
                    true => Step::Started,
                    false => Step::Resumed,
                };
                r.why = None;
            }
            Err(e) => {
                let e = format!("{e:#}");
                if e == crate::fleet::proto::MOVED_ON {
                    r.end(Step::Resumed, "it asks its user something already");
                    return Some(r);
                }
                tracing::warn!(session = %r.session, queued = e.contains(REPLY_QUEUED), "a session did not go on after a restart: {e}");
                match r.tries.len() >= TRIES {
                    true => r.end(Step::GaveUp, format!("tried {TRIES} times: {e}")),
                    false => {
                        r.end(Step::Waiting, e);
                        r.later = Some(now_ms() + self.timing.again.as_millis() as u64);
                    }
                }
            }
        }
        Some(r)
    }

    /// Whether a process that runs now can only be from after the restart, and still lacks the message.
    fn rebooted_or_later(&self, tried: Option<u64>) -> bool {
        self.inner().rebooted || tried.is_some()
    }

    /// What the conversation says, and the message for it.
    async fn look_at(&self, p: &ProfileCli, r: &Resume, up: u64, to: u64) -> Option<Seen> {
        let (dir, r, machine) = (p.dir.clone(), r.clone(), self.machine.clone());
        let looked = tokio::task::spawn_blocking(move || {
            let missed = due::missed(
                &dir,
                &r.was.job,
                &r.session,
                Path::new(&r.was.cwd),
                r.down,
                to,
            );
            let transcript = transcript_of(&dir, &r.was.job, &r.session);
            let lost: Vec<String> = match (&transcript, r.was.what) {
                (Some(t), What::Turn | What::Work) => super::moves::conversation::in_flight(t)
                    .into_iter()
                    .map(|c| c.what)
                    .collect(),
                _ => Vec::new(),
            };
            let first = note::first_line(&machine, r.down, up);
            let queued =
                std::fs::read_to_string(dir.join("jobs").join(&r.was.job).join("state.json"));
            let since = transcript.as_deref().map(|t| tail_since(t, r.down));
            let since = since.unwrap_or_default();
            Seen {
                told: since.contains(&first) || queued.is_ok_and(|q| q.contains(&first)),
                brought_back: since.contains(RESTARTED),
                missed: !missed.is_empty(),
                text: note::text(&note::About {
                    machine: &machine,
                    down: r.down,
                    up,
                    what: r.was.what,
                    needs: r.was.needs.as_deref(),
                    lost: &lost,
                    missed: &missed,
                }),
            }
        });
        looked.await.ok()
    }
}

/// What Claude Code tells a session that it started again after a crash.
const RESTARTED: &str = "this session was automatically restarted after its process exited";

struct Seen {
    /// The message is in its conversation, or waits for its start.
    told: bool,
    /// Claude Code started it again, with a turn.
    brought_back: bool,
    missed: bool,
    text: String,
}

/// What was said to the session after `from`: the rows of its user, as they are in the file.
fn tail_since(transcript: &Path, from: u64) -> String {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 8 << 20;
    let mut bytes = Vec::new();
    let read = std::fs::File::open(transcript).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
        f.take(TAIL).read_to_end(&mut bytes)
    });
    if read.is_err() {
        return String::new();
    }
    let text = String::from_utf8_lossy(&bytes);
    let said = text
        .lines()
        .filter(|l| l.contains("[pooltime]") || l.contains(RESTARTED));
    let after = said.filter(|l| {
        let row: serde_json::Value = serde_json::from_str(l).unwrap_or_default();
        let at = row.get("timestamp").and_then(|t| t.as_str());
        row.get("type").and_then(|t| t.as_str()) != Some("assistant")
            && at.and_then(state::parse_iso_ms).is_some_and(|t| t >= from)
    });
    after.collect::<Vec<_>>().join("\n")
}

/// Start a session with its conversation and nothing to do.
async fn start(p: &ProfileCli, session: &str) -> anyhow::Result<()> {
    let woken = p.cli.wake_session(session).await?;
    let mut woken = woken.ok_or_else(|| anyhow::anyhow!("it is not here any more"))?;
    match woken.restart.take() {
        Some(restart) => restart.await?,
        None => Ok(()),
    }
}

/// The profiles whose Claude Code service answers (asked for the job of `r`: any will do).
async fn served(profiles: &ProfileSet, r: &Resume) -> Vec<String> {
    let mut there = Vec::new();
    for p in profiles.all() {
        if p.cli.job_present(&r.was.job).await.is_some() {
            there.push(p.id.clone());
        }
    }
    there
}

fn transcript_of(dir: &Path, job: &str, session: &str) -> Option<PathBuf> {
    let ids = super::moves::conversation::Ids::of(dir, Some(job), session).ok()?;
    ids.transcript(dir)
}

fn write(path: &Path, value: &impl Serialize) {
    let done = serde_json::to_vec(value)
        .map_err(std::io::Error::other)
        .and_then(|b| crate::fsutil::atomic_write(path, &b, 0o600));
    if let Err(e) = done {
        tracing::warn!("{}: {e}", path.display());
    }
}

/// The sessions that had a process, with what their files say now, and those an earlier restart had
/// not got to.
fn find(
    before: &Running,
    old: Option<&Restart>,
    profiles: &ProfileSet,
    timing: Timing,
) -> Vec<Found> {
    let old = old.map_or(&[][..], |r| &r.sessions);
    let mut found = Vec::new();
    for (id, was) in &before.sessions {
        let earlier = old.iter().find(|r| r.session == *id);
        // Not resumed yet when the machine went down again: a message had started it, say.
        if earlier.is_some_and(Resume::open) {
            continue;
        }
        if was
            .gone
            .is_some_and(|g| before.at.saturating_sub(g) >= GONE_FOR)
        {
            continue;
        }
        let tries = earlier
            .filter(|r| r.runs() && !r.settled)
            .map(|r| r.tries.clone());
        let mut tries = tries.unwrap_or_default();
        let settle = timing.settle.as_millis() as u64;
        if tries
            .last()
            .is_some_and(|t| before.at.saturating_sub(*t) >= settle)
        {
            tries.clear();
        }
        found.push(look_up(id, was.clone(), before.at, tries, profiles));
    }
    for r in old {
        // Started so late that no look had seen it.
        let unseen = r.runs()
            && !r.settled
            && r.tries
                .last()
                .is_some_and(|t| t.saturating_add(5_000) >= before.at)
            && !before.sessions.contains_key(&r.session);
        if r.open() || unseen {
            let mut f = look_up(&r.session, r.was.clone(), r.down, r.tries.clone(), profiles);
            // What it was at when it was cut off, not what a start without its message made of it.
            f.was.what = r.was.what;
            found.push(f);
        }
    }
    found
}

fn look_up(id: &str, mut was: Was, down: u64, tries: Vec<u64>, profiles: &ProfileSet) -> Found {
    let dir = profiles.get(&was.profile).map(|p| p.dir.as_path());
    let job = dir.and_then(|d| state::read(d, &was.job));
    let transcript = dir.and_then(|d| transcript_of(d, &was.job, id));
    let (end, written) = match &transcript {
        Some(t) => was::end_of(t),
        None => (was::End::Over, None::<SystemTime>),
    };
    was.what = was::settle(was.what, down, job.as_ref(), &end, written);
    Found {
        session: id.to_owned(),
        stopped: job.as_ref().and_then(|j| j.state.as_deref()) == Some("stopped"),
        // A file that can't be read (the power went while it was written) is no removed job.
        there: dir.is_some_and(|d| d.join("jobs").join(&was.job).is_dir()),
        kept: dir.is_some_and(|d| board::is_there(d, &was.job)),
        was,
        down,
        tries,
    }
}

/// What becomes of a session whose process is gone. `listed`: Claude Code still lists it.
fn judge(f: Found, listed: bool) -> Resume {
    let mut r = Resume {
        session: f.session,
        was: f.was,
        down: f.down,
        step: Step::Waiting,
        why: None,
        tries: f.tries,
        settled: false,
        later: None,
    };
    r.was.gone = None;
    if !f.there || !listed {
        r.end(Step::Left, "removed, or moved to another machine");
    } else if f.stopped {
        r.end(Step::Left, "stopped");
    } else if f.kept {
        r.end(Step::Left, "an assistant, which something else keeps up");
    } else if r.was.what.rests() {
        r.end(Step::Left, r.was.what.words());
    } else if r.tries.len() >= TRIES {
        r.end(
            Step::GaveUp,
            format!("it went down again soon after each of {TRIES} starts"),
        );
    }
    r
}

#[cfg(test)]
mod tests;
