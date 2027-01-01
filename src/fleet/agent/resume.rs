//! Sessions go on with what they were doing once their machine is back, after a reboot, a power
//! cut or a crash (`docs/fleet.md`, "After a reboot or a power cut").
//!
//! With each listing the agent writes down what every session with a process is at ([`was`]).
//! When it starts and finds those processes gone, it decides once, for each session, whether it
//! goes on, only gets its schedules back, or is left, and why. That is kept too ([`Restart`]), so a
//! second power cut in the middle goes on from there. Then they go one by one, once the fleet
//! server answers.
//!
//! While the machine is up it also starts a session that Claude Code put to sleep while a command of
//! its own ran on, once that is over ([`ended`]).
//!
//! No session is started twice: a message goes the way of a reply, under the session's lock, and
//! into the process it has if it has one by then. It is noted before it goes; when the agent ended
//! in between, the session's conversation says whether it arrived.

pub mod comes_back;
pub mod due;
pub mod ended;
pub mod note;
pub mod was;

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex, MutexGuard, PoisonError};
use std::time::{Duration, Instant, SystemTime};

use serde::{Deserialize, Serialize};

use super::profiles::{ProfileCli, ProfileSet};
use crate::fleet::claude::transcript::is_task_notification;
use crate::fleet::claude::{actions::REPLY_QUEUED, board, jobfiles, lock, state};
use crate::fleet::proto::{NotResumed, RestartResult, SessionInfo, SessionState, SessionStatus};
use crate::util::now_ms;
use ended::Ended;
use was::{Running, Was, What};

/// What runs, in the agent's folder.
const RUNNING: &str = "running.json";
/// What came of the last restart, beside it.
const RESUMES: &str = "resumes.json";
/// How often a session is tried, in all.
const TRIES: usize = 3;
/// A process that is gone is remembered for this long as one that was cut off.
const GONE_FOR: u64 = 3 * 60_000;
/// How long a restart after which every session resumed is worth a line, and how long a session that did not is.
const WELL_FOR: u64 = 24 * 3_600_000;
const FAILED_FOR: u64 = 7 * WELL_FOR;
/// The most of an error that is kept.
const MAX_DETAIL: usize = 200;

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

/// Why a session was left or given up, or waits.
#[derive(Clone, Copy, Debug, PartialEq, Eq, PartialOrd, Ord, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Reason {
    Idle,
    Finished,
    Stopped,
    Removed,
    FolderGone,
    ProfileGone,
    /// An assistant that a keeper of its own starts (`assistant keep`).
    Kept,
    /// Claude Code's file of it can't be read: the power went while it was written, say.
    Damaged,
    /// Its question or prompt can be answered as it is: only its process ended.
    Answerable,
    /// Its process ended after each start.
    Ended,
    /// The machine went down again soon after each start.
    WentDown,
    /// No start worked.
    NotStarted,
    /// On its way to another machine.
    Moving,
    /// It can't be told yet, or its process ended and it is tried again.
    Later,
    /// Something else had started it again.
    Already,
    /// Resuming was turned off before its turn came.
    Off,
    #[serde(other)]
    Other,
}

impl Reason {
    pub fn words(self) -> &'static str {
        match self {
            Reason::Idle => "idle",
            Reason::Finished => "finished",
            Reason::Stopped => "stopped",
            Reason::Removed => "removed or moved away",
            Reason::FolderGone => "its folder is gone",
            Reason::ProfileGone => "its profile is not on this machine any more",
            Reason::Kept => "an assistant, which its own keeper starts",
            Reason::Damaged => "Claude Code's file of it can't be read",
            Reason::Answerable => "its question can still be answered",
            Reason::Ended => "started 3 times, ended each time",
            Reason::WentDown => "started 3 times, went down each time",
            Reason::NotStarted => "could not be started, tried 3 times",
            Reason::Moving => "on its way to another machine",
            Reason::Later => "looked at again soon",
            Reason::Already => "started again by something else",
            Reason::Off => "not started: resuming was turned off",
            Reason::Other => "left",
        }
    }
}

fn no(b: &bool) -> bool {
    !*b
}

fn none(n: &usize) -> bool {
    *n == 0
}

/// One session after a restart, or after Claude Code put it to sleep while it still waited.
#[derive(Clone, Debug, PartialEq, Serialize, Deserialize)]
pub struct Resume {
    pub session: String,
    #[serde(flatten)]
    pub was: Was,
    /// When its machine went down (Unix ms). An earlier one than the restart's where it hadn't
    /// been resumed yet when the machine went down again.
    pub down: u64,
    /// When that machine came up, or the end of its process was seen.
    pub up: u64,
    /// The machine went down, not only its process.
    #[serde(default, skip_serializing_if = "no")]
    pub rebooted: bool,
    /// The worktree it was in is gone: `was.cwd` is the folder it goes on in.
    #[serde(default, skip_serializing_if = "no")]
    pub elsewhere: bool,
    pub step: Step,
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub why: Option<Reason>,
    /// The error, where there was one.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub detail: Option<String>,
    /// When it was started (Unix ms), since it last worked.
    #[serde(default, skip_serializing_if = "Vec::is_empty")]
    pub tries: Vec<u64>,
    /// It got the message of this restart, so that finding it there says nothing of a later try.
    #[serde(default, skip_serializing_if = "no")]
    pub heard: bool,
    /// Its schedules ran by themselves until then (Unix ms): when it was last started, or its process was
    /// seen to be gone after that.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub armed: Option<u64>,
    /// It was listed with a process since its last start.
    #[serde(default, skip_serializing_if = "no")]
    pub seen: bool,
    /// The process it was seen in first since then: the one that was given the message.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub first: Option<u32>,
    /// That one is gone, and with it the message, unless it had read it.
    #[serde(default, skip_serializing_if = "no")]
    pub lost: bool,
    /// The message went then (Unix ms), or may have: kept before it goes, until it is known to have gone.
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub unsure: Option<u64>,
    /// How often in a row it was started because Claude Code had ended it while it waited for something
    /// that ended with it, with nobody writing to it in between.
    #[serde(default, skip_serializing_if = "none")]
    pub rounds: usize,
    /// Commands of its own ran on when Claude Code ended its process.
    #[serde(default, skip_serializing_if = "no")]
    pub ran_on: bool,
    /// It ran for long enough after that, or came to its end.
    #[serde(default, skip_serializing_if = "no")]
    pub settled: bool,
    /// Not before (Unix ms).
    #[serde(default, skip_serializing_if = "Option::is_none")]
    pub later: Option<u64>,
}

impl Resume {
    fn open(&self) -> bool {
        matches!(self.step, Step::Waiting | Step::Sending)
    }

    /// It was started, and that has yet to prove itself.
    fn fresh(&self) -> bool {
        matches!(self.step, Step::Resumed | Step::Started) && !self.settled
    }

    /// Only its command had ended, and no process was cut off: nothing to tell of.
    fn woken(&self) -> bool {
        self.was.asleep.is_some() && !self.rebooted && !self.failed()
    }

    /// It had something to go on with, and didn't.
    pub fn failed(&self) -> bool {
        let left = matches!(
            self.why,
            Some(Reason::FolderGone | Reason::ProfileGone | Reason::Damaged)
        );
        self.step == Step::GaveUp || (self.step == Step::Left && left)
    }

    fn end(&mut self, step: Step, why: Reason) {
        self.step = step;
        self.why = Some(why);
        self.detail = None;
        self.later = None;
    }

    /// It runs, and nothing more is to be done for it.
    fn goes_on(&mut self, why: Option<Reason>) {
        self.end(Step::Resumed, Reason::Already);
        self.why = why;
        self.settled = true;
        self.was.needs = None;
    }

    fn not_resumed(&self) -> NotResumed {
        let why = self.why.unwrap_or(Reason::Other);
        let next = match why {
            Reason::FolderGone => Some("remove it"),
            // Not listed any more, and unreadable: nothing that a view could do.
            Reason::ProfileGone | Reason::Damaged => None,
            _ => Some("message it to try again"),
        };
        NotResumed {
            session_id: self.session.clone(),
            name: self.was.name.clone(),
            was: self.was.what.words().to_owned(),
            why: why.words().to_owned(),
            next: next.map(Into::into),
        }
    }

    /// Why it did not go on, for a person.
    pub fn reason(&self) -> String {
        let why = self.why.unwrap_or(Reason::Other).words();
        match &self.detail {
            Some(d) => format!("{why} ({d})"),
            None => why.to_owned(),
        }
    }
}

/// The machine's last restart, or the last time its sessions all lost their processes.
#[derive(Clone, Debug, Default, PartialEq, Serialize, Deserialize)]
#[serde(default)]
pub struct Restart {
    /// The boot in which this was decided, and when it last was (Unix ms).
    pub boot: String,
    pub at: u64,
    /// The machine itself went down.
    pub rebooted: bool,
    pub down: u64,
    pub up: u64,
    pub sessions: Vec<Resume>,
}

impl Restart {
    /// `None`: there was none, or it can't be read.
    pub fn load(state_dir: &Path) -> Option<Restart> {
        read(&state_dir.join(RESUMES))
    }

    /// What the view and the app show of it (Unix ms `now`). `None`: nothing any more.
    pub fn result(&self, now: u64) -> Option<RestartResult> {
        let all = || self.sessions.iter().filter(|r| !r.woken());
        // Sessions that were cut off later in this boot are news of their own.
        let news = |r: &&Resume| r.step != Step::Left || r.failed() || r.why == Some(Reason::Off);
        let cut = all().filter(news).map(|r| r.up).max();
        let cut = cut.filter(|up| *up > self.up);
        let at = cut.unwrap_or(self.up);
        let rebooted = self.rebooted && cut.is_none();
        let its = || all().filter(|r| r.up >= at);
        if its().any(|r| r.why == Some(Reason::Off)) {
            // Not all were tried, and the owner knows why.
            return None;
        }
        let rests = |r: &&Resume| {
            let why = [Reason::Idle, Reason::Finished, Reason::Stopped];
            r.step == Step::Left && r.why.is_some_and(|w| why.contains(&w))
        };
        let failed = (self.sessions.iter())
            .filter(|r| r.failed() && now.saturating_sub(r.up) < FAILED_FOR)
            .map(Resume::not_resumed)
            .collect();
        let out = RestartResult {
            at,
            rebooted,
            down_ms: (self.up.checked_sub(self.down)).filter(|_| rebooted && self.down > 0),
            resumed: its()
                .filter(|r| matches!(r.step, Step::Resumed | Step::Started))
                .count() as u32,
            to_come: all().filter(|r| r.open()).count() as u32,
            others: its().filter(rests).count() as u32,
            failed,
        };
        let busy = out.to_come > 0 || !out.failed.is_empty();
        // Without a reboot there is nothing to tell but what was cut off.
        let any = rebooted || out.resumed > 0;
        (busy || (any && now.saturating_sub(at) < WELL_FOR)).then_some(out)
    }

    /// No restart: all that was done is to wake sessions whose commands had ended.
    pub fn only_woke(&self) -> bool {
        !self.rebooted && self.sessions.iter().all(Resume::woken)
    }

    /// `30 Dec 00:06:22, back at 30 Dec 00:13:06: 5 resumed, 1 started for its schedule, 3 left (2 idle,
    /// 1 stopped)`.
    pub fn summary(&self) -> String {
        let all = || self.sessions.iter().filter(|r| !r.woken());
        let count = |s: &[Step]| all().filter(|r| s.contains(&r.step)).count();
        let mut parts = Vec::new();
        for (steps, words) in [
            (&[Step::Resumed][..], "resumed"),
            (&[Step::Started], "started for a schedule"),
            (&[Step::Waiting, Step::Sending], "still to come"),
            (&[Step::GaveUp], "given up"),
        ] {
            let n = count(steps);
            if n > 0 {
                parts.push(format!("{n} {words}"));
            }
        }
        let mut why: std::collections::BTreeMap<Reason, usize> = Default::default();
        for r in all().filter(|r| r.step == Step::Left) {
            *why.entry(r.why.unwrap_or(Reason::Other)).or_default() += 1;
        }
        if !why.is_empty() {
            let all: Vec<String> = why
                .iter()
                .map(|(w, n)| format!("{n} {}", w.words()))
                .collect();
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
    /// Its profile is one of this machine's.
    served: bool,
    /// That profile's folder was not there to be read.
    unread: bool,
    /// An earlier restart had given it up, and it hasn't run since.
    gave_up: Option<Reason>,
    /// It was stopped on purpose.
    stopped: bool,
    /// Its job is still here, and Claude Code's file of it can be read.
    there: bool,
    readable: bool,
    /// An assistant that its keeper starts: two would start it twice.
    kept: bool,
    down: u64,
    up: u64,
    rebooted: bool,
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
    /// Since when one that lost its message has another process.
    anew: HashMap<String, Instant>,
    /// The profiles that could not be listed last time.
    away: Vec<String>,
}

pub struct Resumer {
    dir: PathBuf,
    machine: String,
    on: bool,
    timing: Timing,
    boot: String,
    /// See [`keeper`]. By the home this agent started with: it is looked for on other threads, too.
    keeper: Option<PathBuf>,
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
        let keeper = keeper();
        let restart = Restart::load(state_dir);
        let mut inner = Inner::default();
        let mut up = now_ms();
        let before: Option<Running> = read(&state_dir.join(RUNNING));
        if let Some(before) = before.filter(|_| on) {
            inner.rebooted = before.boot != boot;
            // A boot before the last record: the clock was wrong then, or is now.
            up = booted
                .filter(|at| inner.rebooted && *at >= before.at)
                .unwrap_or(up);
            let now = Now {
                boot: &boot,
                machine,
                keeper: keeper.as_deref(),
                up,
                rebooted: inner.rebooted,
                settle: timing.settle.as_millis() as u64,
            };
            let found = find(&before, restart.as_ref(), profiles, &now);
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
        if let Some(r) = inner.restart.as_mut().filter(|_| !on) {
            // So is what was still to be done.
            for r in &mut r.sessions {
                match r.open() {
                    true => r.end(Step::Left, Reason::Off),
                    false => r.settled |= r.fresh(),
                }
            }
            write(&state_dir.join(RESUMES), r);
        }
        Arc::new(Resumer {
            dir: state_dir.to_owned(),
            machine: machine.to_owned(),
            on,
            timing,
            boot,
            keeper,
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

    /// What the report says of the last restart, each session under the name it has now. Nothing while
    /// this is off: nobody looks then whether a session runs again.
    pub fn result(&self, sessions: &[SessionInfo]) -> Option<RestartResult> {
        if !self.on {
            return None;
        }
        let mut out = self.inner().restart.as_ref()?.result(now_ms())?;
        for f in &mut out.failed {
            if let Some(s) = sessions.iter().find(|s| s.session_id == f.session_id) {
                f.name.clone_from(&s.name);
            }
        }
        Some(out)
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
        // One whose folder is not there (a disk that isn't up yet) says nothing either.
        let away = profiles.all().iter().filter(|p| !p.dir.is_dir());
        let mut failed = failed.to_vec();
        failed.extend(away.map(|p| p.id.clone()));
        let mut inner = self.inner();
        inner.away.clone_from(&failed);
        inner.rows = (sessions.iter())
            .map(|s| (s.session_id.clone(), (s.pid, s.state)))
            .collect();
        if inner.found.is_some() && !self.decide(&mut inner, profiles, &failed) {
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
        let mut wake = Vec::new();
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
                let had = inner.running.sessions.get(&s.session_id);
                // Told to since about the last look that saw its process.
                let since = inner.running.at.saturating_sub(10_000);
                let told = had.is_some_and(|w| w.gone.is_none())
                    && ended::stopped(&p.dir, &s.job_id, since);
                let state = job.as_ref().and_then(|j| j.state.as_deref());
                let stopped = told || state == Some("stopped");
                let Some(had) = had.filter(|_| !stopped) else {
                    continue;
                };
                let known = inner.restart.iter().flat_map(|r| &r.sessions);
                let known = known.into_iter().find(|r| r.session == s.session_id);
                // One that is about to be started, or was given up, is left to that.
                let free = known.is_none_or(|r| !r.open() && !r.failed());
                let ended = match had.asleep {
                    // Its user's answer starts one that asks. After a start that took commands over, Claude
                    // Code's file doesn't name those: one that has any looks finished.
                    _ if had.what.asks() || !free => Ended::Other,
                    Some(at) => ended::asleep(&p.dir, &s.job_id, at),
                    None => ended::look(&p.dir, &s.job_id),
                };
                let gone = had.gone.unwrap_or(now);
                let was = |gone: u64, asleep: Option<u64>| Was {
                    gone: Some(gone),
                    asleep,
                    what: match ended {
                        Ended::Other => had.what,
                        _ => What::Work,
                    },
                    ..had.clone()
                };
                match ended {
                    Ended::Waits(at) => {
                        let id = s.session_id.clone();
                        running.sessions.insert(id, was(at, Some(at)));
                    }
                    Ended::Due(at) => wake.push(wakes(s, was(at, Some(at)), at, known, &p.dir)),
                    // It has to be told.
                    Ended::Lost(at) => wake.push(wakes(s, was(at, None), at, known, &p.dir)),
                    // Ended just now, and not on purpose as far as can be told. One that slept was stopped.
                    Ended::Other if had.asleep.is_none() && now.saturating_sub(gone) < GONE_FOR => {
                        running
                            .sessions
                            .insert(s.session_id.clone(), was(gone, None));
                    }
                    Ended::Other => {}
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
                asleep: None,
            };
            running.sessions.insert(s.session_id.clone(), was);
        }
        // Before what runs is written without them.
        self.wake(&mut inner, wake, now);
        let same = running.sessions == inner.running.sessions && running.boot == inner.running.boot;
        let beat = now.saturating_sub(inner.written) >= self.timing.beat.as_millis() as u64;
        inner.running = running;
        if !same || beat {
            inner.written = now;
            write(&self.dir.join(RUNNING), &inner.running);
        }
        self.check(&mut inner, profiles, &failed);
    }

    /// Decide what becomes of each session that ran before. `false`: not yet, as a profile with one of them
    /// could not be listed.
    fn decide(&self, inner: &mut Inner, profiles: &ProfileSet, failed: &[String]) -> bool {
        let waits = (inner.found.iter().flatten()).any(|f| failed.contains(&f.was.profile));
        if waits && self.started.elapsed() < Duration::from_secs(5 * 60) {
            return false;
        }
        let old = inner.restart.take().unwrap_or_default();
        let mut all: Vec<Resume> = Vec::new();
        for mut f in inner.found.take().unwrap_or_default() {
            if f.unread {
                look_up(&mut f, profiles, self.keeper.as_deref());
            }
            let row = inner.rows.get(&f.session).copied();
            if !f.rebooted && row.is_some_and(|(pid, _)| pid.is_some()) {
                // Only the agent was away: it runs, or something started it again.
                continue;
            }
            // Nothing is known of one whose profile can't be listed: its files have to do.
            let listed = row.is_some() || failed.contains(&f.was.profile);
            all.push(judge(f, listed));
        }
        if !inner.rebooted {
            // Those that rest had ended by themselves, as they do.
            all.retain(|r| r.open() || r.failed());
        }
        let same = old.boot == self.boot;
        let mut next = match same || (!inner.rebooted && all.is_empty()) {
            // The agent alone started again: it goes on where it was.
            true => old,
            false => Restart {
                boot: self.boot.clone(),
                at: 0,
                rebooted: inner.rebooted,
                down: inner.down,
                up: self.up,
                sessions: Vec::new(),
            },
        };
        if next == Restart::default() {
            return true;
        }
        if !all.is_empty() || !same {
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
        }
        if next.boot == self.boot {
            next.at = now_ms();
        }
        inner.restart = Some(next);
        self.save(inner);
        true
    }

    /// Start `wake` as sessions are started after a restart.
    fn wake(&self, inner: &mut Inner, wake: Vec<Resume>, now: u64) {
        if wake.is_empty() {
            return;
        }
        let restart = inner.restart.get_or_insert_with(|| Restart {
            boot: self.boot.clone(),
            at: now,
            rebooted: false,
            down: now,
            up: now,
            sessions: Vec::new(),
        });
        for r in wake {
            tracing::info!(session = %r.session, told = r.was.asleep.is_none(), rounds = r.rounds, "Claude Code had ended a session that still waited for something");
            restart.sessions.retain(|o| o.session != r.session);
            restart.sessions.push(r);
        }
        self.save(inner);
    }

    /// Of the sessions resumed: those that ran for long enough worked, and one whose process is gone
    /// again is tried again. One that hadn't gone on and runs by now did after all.
    fn check(&self, inner: &mut Inner, profiles: &ProfileSet, failed: &[String]) {
        let now = now_ms();
        let Inner {
            restart,
            rows,
            gone,
            anew,
            running,
            ..
        } = inner;
        let Some(restart) = restart else {
            return;
        };
        let mut changed = false;
        restart.sessions.retain_mut(|r| {
            // Its rows are old, or none.
            if failed.contains(&r.was.profile) {
                return true;
            }
            let row = rows.get(&r.session);
            if r.failed() {
                match row {
                    // It has one since before that, and did nothing in it yet.
                    Some((Some(_), _))
                        if (r.lost || r.unsure.is_some())
                            && !took_up(r, &r.was, &self.machine, profiles) =>
                    {
                        return true;
                    }
                    Some((Some(_), _)) => r.goes_on(None),
                    // Removed since.
                    None if r.why != Some(Reason::ProfileGone) => {
                        changed = true;
                        return false;
                    }
                    _ => return true,
                }
                changed = true;
                return true;
            }
            if !r.fresh() {
                return true;
            }
            // A long conversation may take a while to come up.
            if lock::is_restarting(&r.session) {
                gone.remove(&r.session);
                return true;
            }
            let pid = row.and_then(|(pid, _)| *pid);
            // Claude Code starts another one by itself: nothing goes to the session before that is up.
            let between = r.step == Step::Resumed && crashed(r, profiles);
            let another = pid.is_some() && r.first.is_some() && pid != r.first;
            if r.step == Step::Resumed && !r.lost && (between || another) {
                (r.lost, changed) = (true, true);
                anew.remove(&r.session);
            }
            if !r.lost && r.first.is_none() && pid.is_some() {
                (r.first, changed) = (pid, true);
            }
            // Until it has gone on, it is as it was before its start: `done`, say.
            let last = running.sessions.get(&r.session);
            let went_on = |r: &Resume| took_up(r, last.unwrap_or(&r.was), &self.machine, profiles);
            let over = match row {
                None | Some((_, SessionState::Stopped)) => true,
                // It sleeps while something of its own runs on.
                Some((None, _)) if last.is_some_and(|w| w.asleep.is_some()) => true,
                Some((_, SessionState::Done)) if went_on(r) => true,
                Some((Some(_), _)) if r.lost && !between && pid != r.first && !went_on(r) => {
                    gone.remove(&r.session);
                    // One that was cut off in a turn is told to go on by Claude Code itself, which writes
                    // that down once the process is up.
                    let since = *anew.entry(r.session.clone()).or_insert_with(Instant::now);
                    if since.elapsed() < self.timing.ended && in_a_turn(r, profiles) {
                        return true;
                    }
                    anew.remove(&r.session);
                    changed = true;
                    tracing::warn!(session = %r.session, "its process ended before it had read what it was resumed with");
                    match r.tries.len() >= TRIES {
                        true => r.end(Step::GaveUp, Reason::Ended),
                        false => r.end(Step::Waiting, Reason::Later),
                    }
                    return true;
                }
                Some((Some(_), _)) => {
                    gone.remove(&r.session);
                    if !r.seen {
                        (r.seen, changed) = (true, true);
                    }
                    let last = r.tries.last().copied().unwrap_or(0);
                    now.saturating_sub(last) >= self.timing.settle.as_millis() as u64
                }
                Some((None, _)) => {
                    let since = *gone.entry(r.session.clone()).or_insert_with(Instant::now);
                    if since.elapsed() < self.timing.ended {
                        return true;
                    }
                    gone.remove(&r.session);
                    changed = true;
                    let (since, on) = (r.tries.last().copied().unwrap_or(r.up), went_on(r));
                    if let Some(w) = last {
                        r.armed = w.gone.or(Some(now));
                        // One that ended before it had read its message is still at what it was at.
                        if on || !w.what.rests() {
                            r.was = Was {
                                gone: None,
                                ..w.clone()
                            };
                        }
                    }
                    let rests = r.was.what.rests() || r.was.what.asks();
                    let dir = profiles.get(&r.was.profile).map(|p| p.dir.as_path());
                    if dir.is_some_and(|d| ended::stopped(d, &r.was.job, since)) {
                        r.end(Step::Left, Reason::Stopped);
                    } else if on && r.seen && rests {
                        // It had done what it was started for, and ended as sessions do.
                        r.settled = true;
                    } else if r.tries.len() >= TRIES {
                        r.end(Step::GaveUp, Reason::Ended);
                    } else {
                        r.end(Step::Waiting, Reason::Later);
                    }
                    return true;
                }
            };
            if over {
                (r.settled, changed) = (true, true);
            }
            true
        });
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
            while let Some(r) = self.next() {
                if let Some(done) = self.one(profiles, r).await {
                    self.came_to(done);
                }
                tokio::time::sleep(self.timing.gap).await;
            }
        }
    }

    fn came_to(&self, done: Resume) {
        tracing::info!(session = %done.session, was = ?done.was.what, step = ?done.step, why = done.why.map_or("", Reason::words), detail = done.detail.as_deref().unwrap_or(""), "session after a restart");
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

    /// The next one that is due.
    fn next(&self) -> Option<Resume> {
        let inner = self.inner();
        if !inner.reached || inner.found.is_some() {
            return None;
        }
        let now = now_ms();
        let restart = inner.restart.as_ref()?;
        let due = |r: &&Resume| r.open() && r.later.is_none_or(|at| at <= now);
        restart.sessions.iter().find(due).cloned()
    }

    /// Note that it is started now, or the message goes unless `silent`, before it does.
    fn claim(&self, r: &mut Resume, silent: bool) {
        let now = now_ms();
        r.step = Step::Sending;
        (r.seen, r.first, r.lost) = (false, None, false);
        if !silent {
            r.unsure.get_or_insert(now);
        }
        r.tries.push(now);
        self.put(r.clone());
    }

    /// Resume one, or find that it has no need of it.
    async fn one(&self, profiles: &ProfileSet, mut r: Resume) -> Option<Resume> {
        let left = |mut r: Resume, why: Reason| {
            r.end(Step::Left, why);
            Some(r)
        };
        let later = |mut r: Resume, why: Reason, detail: Option<String>| {
            r.later = Some(now_ms() + self.timing.again.as_millis() as u64);
            r.why = Some(why);
            r.detail = detail.map(|d| d.chars().take(MAX_DETAIL).collect());
            Some(r)
        };
        let Some(p) = profiles.get(&r.was.profile) else {
            return left(r, Reason::ProfileGone);
        };
        if lock::moving_to(&r.session).is_some() {
            return later(r, Reason::Moving, None);
        }
        if !p.dir.is_dir() {
            // A disk that isn't there yet, say.
            return later(r, Reason::ProfileGone, None);
        }
        if lock::is_restarting(&r.session) {
            return later(r, Reason::Later, None);
        }
        let (dir, job) = (p.dir.clone(), r.was.job.clone());
        let file = tokio::task::spawn_blocking(move || {
            let there = dir.join("jobs").join(&job).is_dir();
            (there, state::read(&dir, &job))
        });
        if stopped_since(p, &r).await? {
            return left(r, Reason::Stopped);
        }
        let recorded = match file.await.ok()? {
            (false, _) => return left(r, Reason::Removed),
            (true, None) => return left(r, Reason::Damaged),
            (_, Some(j)) if j.state.as_deref() == Some("stopped") => {
                return left(r, Reason::Stopped);
            }
            (_, Some(j)) => j.cwd,
        };
        let (dir, job, keeper) = (p.dir.clone(), r.was.job.clone(), self.keeper.clone());
        let kept = move || board::is_there(&dir, &job) && keeper.is_some_and(|k| k.exists());
        if tokio::task::spawn_blocking(kept).await.ok()? {
            return left(r, Reason::Kept);
        }
        if !Path::new(&r.was.cwd).is_dir() {
            // Its worktree was removed: it goes on in its project's folder. Where only a folder in the
            // worktree was, it stays there with its work.
            match recorded.as_deref().and_then(jobfiles::starts_in) {
                Some(at) => {
                    r.elsewhere = jobfiles::left_worktree(&r.was.cwd, at);
                    r.was.cwd = at.to_owned();
                }
                None => return left(r, Reason::FolderGone),
            }
        }
        let (row, running) = match p.cli.session_row(&r.session).await {
            Ok(found) => found,
            Err(e) => {
                let inner = self.inner();
                let listed = inner.rows.contains_key(&r.session);
                if !listed && !inner.away.contains(&p.id) {
                    // Its folder is here still, and Claude Code doesn't know it any more.
                    return left(r, Reason::Removed);
                }
                return later(r, Reason::Later, Some(format!("{e:#}")));
            }
        };
        // Whether a process that runs now can only be from after the restart, and still lacks the message.
        let came = r.rebooted || !r.tries.is_empty();
        if running && !came {
            r.goes_on(Some(Reason::Already));
            return Some(r);
        }
        let served = self.served.get_or_init(|| served(profiles, &r)).await;
        if !running && !came && served.contains(&p.id) {
            if r.was.what.asks() {
                // As after any end of its process: it is started by the answer.
                return left(r, Reason::Answerable);
            }
            if self.started.elapsed() < self.timing.ended {
                // That service starts one that crashed again by itself.
                return later(r, Reason::Later, None);
            }
        }
        let to = row.started_at.filter(|_| running).unwrap_or_else(now_ms);
        let mut seen = self.look_at(p, &r, to).await?;
        if running && seen.brought_back {
            r.goes_on(Some(Reason::Already));
            return Some(r);
        }
        if (seen.told || seen.went_on) && running {
            r.end(Step::Resumed, Reason::Already);
            (r.why, r.heard) = (None, true);
            (r.first, r.lost, r.unsure) = (None, false, None);
            return Some(r);
        }
        // It may have gone a moment ago, before this agent started, say, to a process that takes a while to
        // come up and write it down.
        let coming = |at: u64| now_ms().saturating_sub(at) < self.timing.ended.as_millis() as u64;
        if !seen.told && r.unsure.is_some_and(coming) {
            return later(r, Reason::Later, None);
        }
        if running && r.lost {
            let since = now_ms().saturating_sub(r.tries.last().copied().unwrap_or(0));
            match row.status {
                Some(SessionStatus::Idle) => {}
                // With nothing said for so long that is no turn, but a command in the background, say.
                _ if since >= self.timing.settle.as_millis() as u64 => {}
                // It asks its user something.
                Some(SessionStatus::Waiting) => {
                    r.goes_on(Some(Reason::Already));
                    return Some(r);
                }
                // At something by now. What that is, its conversation says soon.
                _ => return later(r, Reason::Later, None),
            }
        }
        if !running && seen.ended {
            // Somebody started it meanwhile, and it came to its end.
            if !seen.to_come {
                return left(r, Reason::Finished);
            }
            r.was.what = What::Schedule;
            seen = self.look_at(p, &r, to).await?;
        }
        if r.tries.len() >= TRIES {
            let detail = r.detail.take();
            r.end(Step::GaveUp, Reason::NotStarted);
            r.detail = detail;
            return Some(r);
        }
        // Somebody may have opened it while its conversation was read.
        let again = p.cli.session_row(&r.session).await;
        if !again.is_ok_and(|(_, now)| now == running) {
            return later(r, Reason::Later, None);
        }
        if !running && stopped_since(p, &r).await? {
            return left(r, Reason::Stopped);
        }
        // Its schedules come back with it, and Claude Code tells it of a command that ended while it slept;
        // there is nothing to say.
        // It tells of that once: one that has to be started again gets the message.
        let woken = r.was.asleep.is_some() && !r.rebooted && r.tries.is_empty();
        let theirs = r.was.what == What::Schedule || woken;
        let silent = seen.told || (theirs && !seen.missed);
        self.claim(&mut r, silent);
        let done = match (silent, running) {
            (true, true) => Ok(()),
            (true, false) => start(p, &r.session).await,
            // Into the process it has, unless it asks its user something by now, or was stopped.
            (false, true) => p.cli.reply_if_running(&r.session, &seen.text).await,
            (false, false) => p.cli.reply_session(&r.session, &seen.text).await,
        };
        let Err(e) = done else {
            r.heard |= !silent || seen.told;
            (r.armed, r.unsure) = (Some(now_ms()), None);
            r.end(
                match r.heard {
                    true => Step::Resumed,
                    false => Step::Started,
                },
                Reason::Already,
            );
            (r.why, r.was.needs) = (None, None);
            return Some(r);
        };
        let e = format!("{e:#}");
        // The guard of a permission prompt also says so in doubt.
        let asks =
            e == crate::fleet::proto::AT_PROMPT && row.status == Some(SessionStatus::Waiting);
        if e == crate::fleet::proto::MOVED_ON || asks {
            // It asks its user something already.
            r.goes_on(Some(Reason::Already));
            return Some(r);
        }
        tracing::warn!(session = %r.session, queued = e.contains(REPLY_QUEUED), "a session did not go on after a restart: {e}");
        if r.tries.len() >= TRIES {
            r.end(Step::GaveUp, Reason::NotStarted);
            r.detail = Some(e.chars().take(MAX_DETAIL).collect());
            return Some(r);
        }
        r.step = Step::Waiting;
        later(r, Reason::Later, Some(e))
    }

    /// What the conversation says, and the message for it.
    async fn look_at(&self, p: &ProfileCli, r: &Resume, to: u64) -> Option<Seen> {
        let (dir, r, machine) = (p.dir.clone(), r.clone(), self.machine.clone());
        let looked = tokio::task::spawn_blocking(move || {
            let transcript = transcript_of(&dir, &r.was.job, &r.session);
            let talk = transcript.as_deref().map(|t| talk(t, r.down, r.up));
            let talk = talk.unwrap_or_default();
            // It ran until the last thing it said, if that was after the last look.
            let last = match r.rebooted {
                true => talk.before,
                false => talk.last.min(to),
            };
            let missed = due::missed(
                &dir,
                &r.was.job,
                &r.session,
                Path::new(&r.was.cwd),
                r.down.max(last).max(r.armed.unwrap_or(0)),
                to,
            );
            let lost: Vec<String> = match (&transcript, r.was.what) {
                (Some(t), What::Turn | What::Work) => super::moves::conversation::in_flight(t)
                    .into_iter()
                    .filter(|c| r.rebooted || !r.ran_on || c.kind != "bash")
                    .map(|c| c.what)
                    .collect(),
                _ => Vec::new(),
            };
            let first = note::first_line(&machine, r.down, r.up, r.rebooted);
            // Waits for its next start, whether or not a start was thought to have brought it.
            let waits = queued(&dir, &r.was.job, &first);
            let theirs = !waits && queued_by_others(&dir, &r.was.job);
            // An earlier try's may have been read: only what came after the last one counts, as in
            // `took_up`, or after the first of those that may have arrived.
            let since = r.unsure.or(r.tries.last().copied().filter(|_| r.lost));
            let own = since.map(|at| {
                let own = transcript.as_deref().map(|t| self::talk(t, at, at));
                own.unwrap_or_default()
            });
            let there = match &own {
                // One that waited in a process that is gone went with that.
                Some(own) if r.lost => &own.read,
                own => &own.as_ref().unwrap_or(&talk).said,
            };
            let over = (transcript.as_deref()).is_some_and(|t| was::end_of(t).0 == was::End::Over);
            // With these its turn is over while there is more to come.
            let more = match r.was.what {
                What::Schedule => true,
                What::Work => r.seen,
                _ => false,
            };
            Seen {
                told: waits || ((!r.heard || own.is_some()) && there.contains(&first)),
                went_on: r.lost && own.as_ref().is_some_and(|t| t.worked || t.spoken),
                brought_back: own.as_ref().unwrap_or(&talk).said.contains(RESTARTED),
                ended: talk.worked && over && !waits && !more,
                to_come: transcript.as_deref().is_some_and(|t| due::to_come(t, to)),
                missed: !missed.is_empty(),
                text: note::text(&note::About {
                    machine: &machine,
                    down: r.down,
                    up: r.up,
                    rebooted: r.rebooted,
                    again: r.heard && (own.is_none() || talk.read.contains(&first)),
                    spoken: talk.spoken || theirs,
                    ran_on: r.ran_on && !r.rebooted,
                    elsewhere: r.elsewhere.then_some(r.was.cwd.as_str()),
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
    /// It lost the message, and has done something since.
    went_on: bool,
    /// Claude Code started it again, with a turn.
    brought_back: bool,
    /// It has worked since its machine is back, and that is over.
    ended: bool,
    /// It has a schedule of its own that is still to come.
    to_come: bool,
    missed: bool,
    text: String,
}

/// Whether a message with `first` waits for the job's next start.
fn queued(dir: &Path, job: &str, first: &str) -> bool {
    let file = dir.join("jobs").join(job).join("state.json");
    std::fs::read_to_string(file).is_ok_and(|q| q.contains(first))
}

/// Whether a message of somebody else waits for the job's next start.
fn queued_by_others(dir: &Path, job: &str) -> bool {
    let file = dir.join("jobs").join(job).join("state.json");
    let v = read::<serde_json::Value>(&file).unwrap_or_default();
    let text = v.get("queuedPrompt").and_then(|q| q.as_str());
    text.is_some_and(|t| !t.is_empty() && !t.starts_with("[pooltime]"))
}

/// What a conversation says of the time around a restart.
#[derive(Default)]
struct Talk {
    /// pooltime's and Claude Code's own messages since the machine went down, as they are in the file.
    said: String,
    /// Those of them that the session has read: the others only waited for it.
    read: String,
    /// Somebody else has written to the session since it was back.
    spoken: bool,
    /// The model has answered since then.
    worked: bool,
    /// The last row from before that, and the last of all (Unix ms).
    before: u64,
    last: u64,
}

fn talk(transcript: &Path, down: u64, up: u64) -> Talk {
    use std::io::{Read, Seek, SeekFrom};
    const TAIL: u64 = 8 << 20;
    let mut talk = Talk::default();
    let mut bytes = Vec::new();
    let read = std::fs::File::open(transcript).and_then(|mut f| {
        let len = f.metadata()?.len();
        f.seek(SeekFrom::Start(len.saturating_sub(TAIL)))?;
        f.take(TAIL).read_to_end(&mut bytes)
    });
    if read.is_err() {
        return talk;
    }
    for line in String::from_utf8_lossy(&bytes).lines() {
        let row: serde_json::Value = serde_json::from_str(line).unwrap_or_default();
        let text = |k: &str| row.get(k).and_then(|t| t.as_str());
        let flag = |k: &str| row.get(k).and_then(|t| t.as_bool()) == Some(true);
        let Some(at) = text("timestamp").and_then(state::parse_iso_ms) else {
            continue;
        };
        let kind = text("type").unwrap_or_default();
        let ours = line.contains("[pooltime]") || line.contains(RESTARTED);
        if at >= down && ours && kind != "assistant" {
            talk.said.push_str(line);
            talk.said.push('\n');
        }
        // One read in the middle of a turn is no row of its user's.
        let within = row.pointer("/attachment/type").and_then(|t| t.as_str());
        let read = kind == "user" || within == Some("queued_command");
        if at >= down && ours && read && !flag("isSidechain") {
            talk.read.push_str(line);
            talk.read.push('\n');
        }
        if !matches!(kind, "user" | "assistant") || flag("isSidechain") {
            continue;
        }
        talk.last = talk.last.max(at);
        if at < up {
            talk.before = talk.before.max(at);
            continue;
        }
        if kind == "assistant" {
            // Claude Code writes rows of its own, too.
            let model = row.pointer("/message/model").and_then(|m| m.as_str());
            talk.worked |= model != Some("<synthetic>");
        } else if !ours && !flag("isMeta") {
            let content = row.pointer("/message/content");
            let origin = row.pointer("/origin/kind").and_then(|o| o.as_str());
            if content.is_some_and(|c| is_task_notification(origin, c)) {
                continue;
            }
            talk.spoken |= match content {
                Some(serde_json::Value::Array(all)) => all
                    .iter()
                    .any(|b| b["type"] == "text" || b["type"] == "image"),
                Some(c) => c.is_string(),
                None => false,
            };
        }
    }
    talk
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

/// This start of the agent.
struct Now<'a> {
    boot: &'a str,
    machine: &'a str,
    keeper: Option<&'a Path>,
    up: u64,
    rebooted: bool,
    settle: u64,
}

/// The sessions that had a process, with what their files say now, and those an earlier restart had
/// not got to. What was decided in this boot already stays decided: [`Resumer::check`] and
/// [`Resumer::drive`] go on with it.
fn find(
    before: &Running,
    old: Option<&Restart>,
    profiles: &ProfileSet,
    now: &Now<'_>,
) -> Vec<Found> {
    let same = old.is_some_and(|r| r.boot == now.boot);
    // The agent ended before it wrote down what runs since.
    let just = old.is_some_and(|r| same && before.at <= r.at);
    let old = old.map_or(&[][..], |r| &r.sessions);
    let found = |id: &str, was: &Was, down: u64, tries: Vec<u64>| {
        let mut f = Found {
            session: id.to_owned(),
            was: was.clone(),
            served: false,
            unread: false,
            gave_up: None,
            stopped: false,
            there: false,
            readable: false,
            kept: false,
            down,
            up: now.up,
            rebooted: now.rebooted,
            tries,
        };
        look_up(&mut f, profiles, now.keeper);
        f
    };
    // Started, and the machine went down before it got to anything: what it was at before still holds.
    let cut_short = |r: &Resume| {
        let was = before.sessions.get(&r.session);
        r.fresh() && (!r.seen || was.is_some_and(|w| !took_up(r, w, now.machine, profiles)))
    };
    let cut_short: Vec<&str> = (old.iter())
        .filter(|r| !same && cut_short(r))
        .map(|r| r.session.as_str())
        .collect();
    let mut all = Vec::new();
    for (id, was) in &before.sessions {
        let earlier = old.iter().find(|r| r.session == *id);
        if earlier.is_some_and(|r| {
            r.open()
                || r.step == Step::GaveUp
                || (same && r.fresh())
                || cut_short.contains(&id.as_str())
                || just
        }) {
            continue;
        }
        match was.gone {
            // Seen to end while the machine was up: sessions do.
            Some(_) if !now.rebooted => continue,
            Some(at) if was.asleep.is_none() && before.at.saturating_sub(at) >= GONE_FOR => {
                continue
            }
            // Put to sleep while the agent was away: [`Resumer::look`] sees to it.
            None if !now.rebooted && !was.what.asks() && put_to_sleep(was, profiles) => continue,
            // It only waited to be asked something else.
            _ if !now.rebooted && was.what == What::Asked => continue,
            _ => {}
        }
        let tries = earlier.filter(|r| r.fresh()).map(|r| r.tries.clone());
        let mut tries = tries.unwrap_or_default();
        let ran = tries.last().map(|t| before.at.saturating_sub(*t));
        if ran.is_some_and(|ran| ran >= now.settle) {
            tries.clear();
        }
        all.push(found(id, was, before.at, tries));
    }
    if same {
        return all;
    }
    // Not resumed yet when the machine went down again, or so late that it hadn't taken it up. One that
    // was given up stays that.
    for r in old {
        let gave_up = r.why.filter(|_| r.step == Step::GaveUp);
        if !(gave_up.is_some() || r.open() || cut_short.contains(&r.session.as_str())) {
            continue;
        }
        let mut f = found(&r.session, &r.was, r.down, r.tries.clone());
        let now_at = std::mem::replace(&mut f.was.what, r.was.what);
        f.gave_up = gave_up;
        if gave_up.is_some() {
            // Not of this restart: what is said of it has an end.
            (f.up, f.rebooted) = (r.up, r.rebooted);
        }
        let dir = profiles.get(&r.was.profile).map(|p| p.dir.as_path());
        let first = note::first_line(now.machine, r.down, r.up, r.rebooted);
        let arrived = |d: &Path| {
            let said = transcript_of(d, &r.was.job, &r.session);
            // One that only waited in the process it had then is gone with that.
            said.is_some_and(|t| talk(&t, r.down, r.up).read.contains(&first))
                || queued(d, &r.was.job, &first)
        };
        let told = dir.is_some_and(arrived);
        let said = dir.and_then(|d| transcript_of(d, &r.was.job, &r.session));
        let since = said.as_deref().map(|t| talk(t, r.down, r.up));
        if let Some(t) = said.filter(|_| !told && since.is_some_and(|t| t.spoken || t.worked)) {
            // Somebody else got it going in between: it is about what it was at then, and not, as after a
            // start without its message, about what it was at before.
            let answered = now_at.asks() && was::end_of(&t).0 == was::End::Model;
            f.was.what = if answered { What::Turn } else { now_at };
            f.was.needs = f.was.needs.filter(|_| f.was.what.asks());
            if gave_up.is_none() {
                f.down = f.down.max(before.at);
            }
        }
        // One that was given up keeps both its times: they find its message again.
        if told && gave_up.is_none() {
            // It has what was due until then.
            f.down = f.down.max(before.at);
        }
        all.push(f);
    }
    all
}

/// Whether somebody stopped the session since it was last seen at work, which has the last word.
async fn stopped_since(p: &ProfileCli, r: &Resume) -> Option<bool> {
    let since = stop_counts_from(&r.was, r.down);
    let (dir, job) = (p.dir.clone(), r.was.job.clone());
    let stopped = tokio::task::spawn_blocking(move || ended::stopped(&dir, &job, since));
    stopped.await.ok()
}

fn stop_counts_from(was: &Was, down: u64) -> u64 {
    was.asleep.unwrap_or(down)
}

/// Whether Claude Code itself ended its process.
fn put_to_sleep(was: &Was, profiles: &ProfileSet) -> bool {
    let p = profiles.get(&was.profile);
    p.is_some_and(|p| ended::by_itself(p.dir.as_path(), &was.job).is_some())
}

/// The start of a session that Claude Code ended at `at` while it waited, by what is `known` of its last
/// one. Without `asleep` in `was` it waited for something that ended with it. That can come again an hour
/// after each start, so it has an end, too.
fn wakes(s: &SessionInfo, was: Was, at: u64, known: Option<&Resume>, dir: &Path) -> Resume {
    let lost = was.asleep.is_none();
    let before = known.filter(|_| lost).and_then(|r| {
        let last = *r.tries.last()?;
        let said = transcript_of(dir, &was.job, &s.session_id);
        let spoken = said.is_some_and(|t| talk(&t, last, last).spoken);
        (!spoken).then_some(r.rounds)
    });
    let ran_on = ended::ran_on(dir, &was.job, at);
    let mut r = Resume {
        session: s.session_id.clone(),
        was: Was { gone: None, ..was },
        down: at,
        up: now_ms(),
        rebooted: false,
        elsewhere: false,
        step: Step::Waiting,
        why: None,
        detail: None,
        tries: Vec::new(),
        heard: false,
        armed: None,
        seen: false,
        first: None,
        lost: false,
        unsure: None,
        rounds: before.unwrap_or(0) + usize::from(lost),
        ran_on,
        settled: false,
        later: None,
    };
    if r.rounds > TRIES {
        r.end(Step::GaveUp, Reason::Ended);
    }
    r
}

/// Whether a session has gone on since its last start, by its conversation. Its process is there, and
/// looks idle, for a moment before it has read its message or armed its schedules (`was`: at the last
/// look).
fn took_up(r: &Resume, was: &Was, machine: &str, profiles: &ProfileSet) -> bool {
    if r.step == Step::Started && r.was.asleep.is_none() && !was.what.rests() {
        return true;
    }
    let since = r.tries.last().copied().unwrap_or(r.up);
    let transcript = (profiles.get(&r.was.profile))
        .and_then(|p| transcript_of(p.dir.as_path(), &r.was.job, &r.session));
    transcript.is_some_and(|t| {
        let talk = talk(&t, since, since);
        let first = note::first_line(machine, r.down, r.up, r.rebooted);
        talk.worked || talk.spoken || talk.read.contains(&first)
    })
}

/// Whether the conversation of `r` ends in the middle of a turn.
fn in_a_turn(r: &Resume, profiles: &ProfileSet) -> bool {
    let p = profiles.get(&r.was.profile);
    let t = p.and_then(|p| transcript_of(p.dir.as_path(), &r.was.job, &r.session));
    t.is_some_and(|t| was::end_of(&t).0 != was::End::Over)
}

/// Whether the process of `r` ended by itself and Claude Code has yet to start another, which it does
/// after 10 s. It says so only in its file of the job (docs/spikes.md).
fn crashed(r: &Resume, profiles: &ProfileSet) -> bool {
    let p = profiles.get(&r.was.profile);
    let job = p.and_then(|p| state::read(&p.dir, &r.was.job));
    let state = job.and_then(|j| j.state);
    matches!(state.as_deref(), Some("crashed" | "resuming"))
}

/// Read what the files say of `f`.
fn look_up(f: &mut Found, profiles: &ProfileSet, keeper: Option<&Path>) {
    let Some(p) = profiles.get(&f.was.profile) else {
        f.was.what = was::settle(f.was.what, f.down, None, &was::End::Over, None);
        return;
    };
    let dir = p.dir.as_path();
    f.served = true;
    f.unread = !dir.is_dir();
    let job = state::read(dir, &f.was.job);
    let (end, written) = match transcript_of(dir, &f.was.job, &f.session) {
        Some(t) => was::end_of(&t),
        None => (was::End::Over, None::<SystemTime>),
    };
    f.was.what = was::settle(f.was.what, f.down, job.as_ref(), &end, written);
    if f.was.asleep.is_some() && f.was.what.rests() {
        // Its file doesn't name a command that a start had taken over.
        f.was.what = What::Work;
    }
    f.stopped = job.as_ref().and_then(|j| j.state.as_deref()) == Some("stopped")
        || ended::stopped(dir, &f.was.job, stop_counts_from(&f.was, f.down));
    f.there = dir.join("jobs").join(&f.was.job).is_dir();
    f.readable = job.is_some();
    f.kept = board::is_there(dir, &f.was.job) && keeper.is_some_and(Path::exists);
}

/// What launchd has where the assistants of this machine are started again by their own keeper
/// (`assistant keep`). Other sessions have a board, too.
fn keeper() -> Option<PathBuf> {
    const KEEPER: &str = "Library/LaunchAgents/dev.pooltime.assistants-keep.plist";
    crate::config::home_dir().map(|h| h.join(KEEPER))
}

/// What becomes of a session whose process is gone. `listed`: Claude Code still lists it.
fn judge(f: Found, listed: bool) -> Resume {
    let mut r = Resume {
        session: f.session,
        was: f.was,
        down: f.down,
        up: f.up,
        rebooted: f.rebooted,
        elsewhere: false,
        step: Step::Waiting,
        why: None,
        detail: None,
        tries: f.tries,
        heard: false,
        armed: None,
        seen: false,
        first: None,
        lost: false,
        unsure: None,
        rounds: 0,
        ran_on: false,
        settled: false,
        later: None,
    };
    r.was.gone = None;
    let left = match r.was.what {
        _ if f.served && !f.unread && !f.there => Some(Reason::Removed),
        _ if f.stopped => Some(Reason::Stopped),
        _ if f.kept => Some(Reason::Kept),
        What::Idle => Some(Reason::Idle),
        What::Finished => Some(Reason::Finished),
        _ if !f.served => Some(Reason::ProfileGone),
        // It waits for that folder.
        _ if f.unread => None,
        _ if !f.readable => Some(Reason::Damaged),
        _ if !listed => Some(Reason::Removed),
        _ => None,
    };
    if let Some(why) = left {
        r.end(Step::Left, why);
    } else if let Some(why) = f.gave_up {
        r.end(Step::GaveUp, why);
    } else if r.tries.len() >= TRIES {
        r.end(Step::GaveUp, Reason::WentDown);
    }
    r
}

#[cfg(test)]
mod tests;
