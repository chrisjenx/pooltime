//! Whether whoever uses this machine waits for it, told by timing a program that does nothing. The
//! load doesn't say: on a Mac hundreds of short processes a second queue for the few services that
//! check each new one, and everything else that starts queues with them, while cores stay free; and
//! a high load is often one that nobody notices.
//!
//! It costs a few milliseconds of processor time every [`super::EVERY`].

use std::collections::{HashMap, VecDeque};
use std::process::{Command, Stdio};
use std::sync::mpsc::{channel, Receiver, RecvTimeoutError};
use std::time::{Duration, Instant};

use super::{Key, Proc, WINDOW};
use crate::fleet::proto::Starts;

/// Programs started each time, and the pause between them: one alone may hit a quiet moment.
const TIMES: u32 = 5;
const PAUSE: Duration = Duration::from_millis(20);
/// Slow from here on. A calm Mac takes 1 to 2 ms and one with all cores computing 3 to 4; one whose
/// new processes queue takes 7 to 30.
const SLOW: Duration = Duration::from_millis(6);
/// On a machine that always takes long (a virus scanner, say), this many times its best. No more than
/// [`BEST_AT_MOST`] counts as that: an agent that began on a slow machine has seen no better.
const TIMES_BEST: u32 = 4;
const BEST_AT_MOST: Duration = Duration::from_micros(2_500);
/// A look waits no longer than this; then it is a slow one.
const PATIENCE: Duration = Duration::from_secs(2);
/// Of the last [`WINDOW`] looks, this many slow ones say so, and this few take it back.
const ON: usize = 3;
const OFF: usize = 1;
/// Fewer programs a second don't hold a Mac up; a calm one starts 50 to 130.
const MANY: f64 = 300.0;
/// Processes younger than this tell who starts many.
const YOUNG_MS: u64 = 1_000;
/// Fewer young ones than this in all looks say nothing.
const ENOUGH: usize = 8;

/// One timing: how long a start took on average, and a new process's id if there is one yet.
#[derive(Clone, Copy, Debug)]
pub(super) struct Timing {
    pub took: Duration,
    pub pid: Option<u32>,
}

/// Times starts in a thread of their own: on a stuck machine one may not end for minutes.
#[derive(Default)]
pub(super) struct Timer {
    /// Still under way since an earlier look.
    running: Option<Receiver<Option<Timing>>>,
}

impl Timer {
    /// `None` when nothing could be started.
    pub(super) fn time(&mut self) -> Option<Timing> {
        self.wait_for(time, PATIENCE)
    }

    fn wait_for(
        &mut self,
        time: impl FnOnce() -> Option<Timing> + Send + 'static,
        patience: Duration,
    ) -> Option<Timing> {
        let running = match self.running.take() {
            Some(r) => r,
            None => {
                let (done, running) = channel();
                let thread = std::thread::Builder::new().name("starts".into());
                thread.spawn(move || done.send(time())).ok()?;
                running
            }
        };
        match running.recv_timeout(patience) {
            Ok(t) => t,
            Err(RecvTimeoutError::Disconnected) => None,
            Err(RecvTimeoutError::Timeout) => {
                self.running = Some(running);
                Some(Timing {
                    took: patience,
                    pid: None,
                })
            }
        }
    }
}

/// `None` when there is no such program.
fn time() -> Option<Timing> {
    let program = ["/usr/bin/true", "/bin/true"]
        .into_iter()
        .find(|p| std::path::Path::new(p).exists())?;
    let mut took = Duration::ZERO;
    let mut pid = 0;
    for i in 0..TIMES {
        if i > 0 {
            std::thread::sleep(PAUSE);
        }
        let at = Instant::now();
        let mut child = Command::new(program)
            .stdin(Stdio::null())
            .stdout(Stdio::null())
            .stderr(Stdio::null())
            .spawn()
            .ok()?;
        pid = child.id();
        child.wait().ok()?;
        took += at.elapsed();
    }
    Some(Timing {
        took: took / TIMES,
        pid: Some(pid),
    })
}

/// How many processes started between two ids. macOS counts ids up by one for each and starts
/// over after 99999; on Linux threads take ids too, so there it says nothing.
fn started(before: u32, now: u32) -> Option<u32> {
    const LAST: u32 = 99_999;
    cfg!(target_os = "macos").then(|| {
        if now >= before {
            now - before
        } else {
            (now + LAST).saturating_sub(before)
        }
    })
}

#[derive(Default)]
struct Look {
    slow: bool,
    /// Seconds since the look before, and the processes started in them.
    started: Option<(f64, u32)>,
    /// Young processes by project.
    young: HashMap<Option<String>, usize>,
}

/// Turns timings into [`Starts`].
#[derive(Default)]
pub(super) struct Pace {
    best: Option<Duration>,
    pid: Option<u32>,
    /// Since `pid` was the newest.
    since_pid: Duration,
    looks: VecDeque<Look>,
    slow: bool,
}

impl Pace {
    /// `None` until there are enough looks to tell. A look that found out nothing changes nothing.
    pub(super) fn add(
        &mut self,
        timing: Option<Timing>,
        elapsed: Duration,
        young: HashMap<Option<String>, usize>,
    ) -> Option<Starts> {
        self.since_pid += elapsed;
        if let Some(t) = timing {
            let best = self.best.map_or(t.took, |b| b.min(t.took));
            self.best = Some(best);
            let mut new = None;
            if let Some(pid) = t.pid {
                let secs = std::mem::take(&mut self.since_pid).as_secs_f64();
                let before = self.pid.replace(pid).filter(|_| secs > 0.0);
                new = before.and_then(|b| started(b, pid)).map(|n| (secs, n));
            }
            self.looks.push_back(Look {
                slow: t.took >= SLOW.max(best.min(BEST_AT_MOST) * TIMES_BEST),
                started: new,
                young,
            });
            while self.looks.len() > WINDOW {
                self.looks.pop_front();
            }
        }
        if self.looks.len() < ON {
            return None;
        }
        let slow = self.looks.iter().filter(|l| l.slow).count();
        self.slow = slow > OFF && (self.slow || slow >= ON);
        Some(if self.slow {
            self.why()
        } else {
            Starts::default()
        })
    }

    fn why(&self) -> Starts {
        let mut starts = Starts {
            slow: true,
            ..Starts::default()
        };
        let (secs, n) = self
            .looks
            .iter()
            .filter_map(|l| l.started)
            .fold((0.0, 0.0), |(s, n), (secs, k)| (s + secs, n + f64::from(k)));
        let rate = if secs > 0.0 { n / secs } else { 0.0 };
        if rate < MANY {
            return starts;
        }
        let mut young: HashMap<Option<&str>, usize> = HashMap::new();
        for (project, n) in self.looks.iter().flat_map(|l| &l.young) {
            *young.entry(project.as_deref()).or_default() += n;
        }
        let all: usize = young.values().sum();
        let most = young
            .into_iter()
            .find(|(p, n)| p.is_some() && all >= ENOUGH && n * 2 > all);
        let share = most.map_or(1.0, |(_, n)| n as f64 / all as f64);
        starts.project = most.and_then(|(p, _)| p).map(str::to_owned);
        starts.per_sec = Some(round(rate * share));
        starts
    }
}

/// Two digits that count: it is an estimate, and shouldn't move all the time.
fn round(n: f64) -> u32 {
    let step = 10f64.powf(n.max(1.0).log10().floor() - 1.0).max(1.0);
    ((n / step).round() * step) as u32
}

/// The processes that started just now, by project.
pub(super) fn young(procs: &[Proc], keys: &[Key], now_ms: u64) -> HashMap<Option<String>, usize> {
    let mut out = HashMap::new();
    for (p, k) in procs.iter().zip(keys) {
        if now_ms.saturating_sub(p.started_ms) < YOUNG_MS {
            *out.entry(k.project.clone()).or_default() += 1;
        }
    }
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    const STEP: Duration = Duration::from_secs(15);

    fn add(p: &mut Pace, ms: u64, pid: u32, young: &[(Option<&str>, usize)]) -> Option<Starts> {
        let young = young
            .iter()
            .map(|(p, n)| (p.map(str::to_owned), *n))
            .collect();
        let took = Duration::from_millis(ms);
        let pid = Some(pid);
        p.add(Some(Timing { took, pid }), STEP, young)
    }

    fn slow(took: &[u64]) -> Vec<Option<bool>> {
        let mut p = Pace::default();
        let each = took.iter().map(|ms| add(&mut p, *ms, 100, &[]));
        each.map(|s| s.map(|s| s.slow)).collect()
    }

    #[test]
    fn slow_when_most_of_the_last_minute_was_and_until_it_is_over() {
        let (y, n) = (Some(true), Some(false));
        for (took, want) in [
            // Calm, and all cores computing.
            (vec![1, 2, 4, 5], vec![None, None, n, n]),
            // One long wait, of a machine that slept, is none.
            (vec![1, 1, 900, 1, 1], vec![None, None, n, n, n]),
            // On at three of four, and one quick look in between doesn't take it back.
            (vec![1, 9, 11, 14, 3, 12], vec![None, None, n, y, y, y]),
            (vec![1, 9, 9, 9, 1, 1, 1], vec![None, None, n, y, y, y, n]),
            // Two of four don't turn it on.
            (vec![1, 9, 1, 9, 1, 9], vec![None, None, n, n, n, n]),
            // Always long is how this machine is; far longer is slow there too.
            (
                vec![9, 9, 9, 9, 50, 50, 50],
                vec![None, None, n, n, n, n, y],
            ),
            // Slow already when the agent began.
            (vec![12, 13, 12, 1, 1, 1], vec![None, None, y, y, y, n]),
        ] {
            assert_eq!(slow(&took), want, "{took:?}");
        }
    }

    #[test]
    fn many_starts_are_named_with_who_starts_most() {
        let web = Some("webshop");
        // Per look: processes started in 15 s, and the young ones seen.
        let run = |n: u32, young: &[(Option<&str>, usize)]| {
            let mut p = Pace::default();
            add(&mut p, 1, 90_000, &[]);
            let mut last = None;
            for i in 1..=4 {
                // Ids start over after 99999.
                let pid = (90_000 + i * n - 1) % 99_999 + 1;
                last = add(&mut p, 12, pid, young);
            }
            last.unwrap()
        };
        let starts = |per_sec: Option<u32>, project: Option<&str>| Starts {
            slow: true,
            per_sec: per_sec.filter(|_| cfg!(target_os = "macos")),
            project: project
                .filter(|_| cfg!(target_os = "macos"))
                .map(str::to_owned),
        };
        assert_eq!(run(9_330, &[(web, 6)]), starts(Some(620), web));
        // Its part of them.
        let most = [(web, 6), (None, 2)];
        assert_eq!(run(12_000, &most), starts(Some(600), web));
        // Nobody starts most, too few were seen, or whoever does works in no project.
        for young in [
            vec![(web, 3), (Some("maps"), 3)],
            vec![(web, 1)],
            vec![(None, 9), (web, 1)],
        ] {
            assert_eq!(run(9_330, &young), starts(Some(620), None), "{young:?}");
        }
        // As many as on any calm Mac: not the reason.
        assert_eq!(run(1_900, &[(web, 6)]), starts(None, None));
    }

    #[test]
    fn a_look_that_found_out_nothing_changes_nothing() {
        let mut p = Pace::default();
        let mut last = None;
        for i in 0..4 {
            last = add(&mut p, 12, 1_000 + i * 9_330, &[]);
        }
        assert!(last.as_ref().is_some_and(|s| s.slow));
        assert_eq!(p.add(None, STEP, HashMap::new()), last);
        // Its time counts with the next one's.
        assert_eq!(add(&mut p, 12, 1_000 + 5 * 9_330, &[]), last);
    }

    #[test]
    fn a_start_that_does_not_end_is_a_slow_one_and_holds_nothing_up() {
        let mut timer = Timer::default();
        let (end, ended) = channel::<()>();
        let stuck = move || {
            let _ = ended.recv();
            Some(Timing {
                took: Duration::from_secs(60),
                pid: Some(7),
            })
        };
        let short = Duration::from_millis(5);
        let t = timer.wait_for(stuck, short).unwrap();
        assert_eq!((t.took, t.pid), (short, None));
        // No second one is started beside it.
        let t = timer.wait_for(|| panic!("a second one"), short).unwrap();
        assert_eq!(t.pid, None);
        end.send(()).unwrap();
        let long = Duration::from_secs(60);
        let t = timer.wait_for(|| panic!("a second one"), long).unwrap();
        assert_eq!(t.pid, Some(7));
        assert!(timer.running.is_none());
    }

    #[test]
    fn the_numbers_are_round() {
        for (n, want) in [(304.0, 300), (616.0, 620), (1_436.0, 1_400), (87.4, 87)] {
            assert_eq!(round(n), want);
        }
    }

    #[test]
    fn a_program_that_does_nothing_can_be_timed() {
        let t = time().expect("there is a `true`");
        assert!(t.pid.is_some_and(|p| p > 0) && !t.took.is_zero());
    }
}
