//! What uses this machine's processor and memory, grouped into things a person recognises (an
//! emulator, a build daemon, a session's commands) and tied to the project and session that
//! started them. Sampled every [`EVERY`] and averaged over the last [`WINDOW`] samples: builds
//! and emulators come in bursts that one look would miss or overstate.
//!
//! Reads the kernel's counters directly (libproc, `/proc`) rather than running `ps`: a machine
//! that is already short of processor pays a few milliseconds a sample. Command lines and
//! environments can hold secrets, so only a known name leaves this file: the kind, an emulator's
//! or simulator's name, a simulator's device id, the program's name, and the value of
//! `CLAUDE_CODE_SESSION_ID`.

use std::collections::{HashMap, HashSet, VecDeque};
use std::path::{Path, PathBuf};
use std::sync::{Arc, Mutex};
use std::time::{Duration, Instant};

use crate::fleet::proto::{Starts, Usage, UsageGroup};

pub mod simulators;
mod starts;
use simulators::{Simulators, Users};

pub const EVERY: Duration = Duration::from_secs(15);
/// Samples averaged: a minute.
const WINDOW: usize = 4;
/// Groups reported, the biggest first; the rest count as `other`.
const MAX_GROUPS: usize = 30;
/// Smaller groups are left to `other`.
const MIN_CORES: f64 = 0.05;
const MIN_MEM: u64 = 200 << 20;

const SESSION_VAR: &str = "CLAUDE_CODE_SESSION_ID=";

/// One process as the kernel tells it, now.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct Proc {
    pub pid: u32,
    pub ppid: u32,
    pub started_ms: u64,
    /// With the pid, tells a process from a later one with the same pid. Not `started_ms`: on
    /// Linux that moves when the clock is set.
    pub start_id: u64,
    /// Processor time used by itself, and by its children that ended (theirs included).
    pub cpu_ns: u64,
    pub child_ns: u64,
    pub mem_bytes: u64,
    pub cwd: Option<PathBuf>,
    pub what: What,
}

/// What a process is, from its command line; read once per process.
#[derive(Clone, Debug, Default, PartialEq)]
pub struct What {
    pub kind: String,
    pub detail: Option<String>,
    pub session: Option<String>,
    pub warning: Option<String>,
    /// A filter (`cat`, `grep x`) that reads nothing but its input.
    pub waits_for_input: bool,
    /// The shell Claude Code runs a command in, or a subshell of it.
    pub wrapper: bool,
    /// The randomly named temporary folder in which a shell waits for a file ([`waits_in`]).
    pub waits_in: Option<PathBuf>,
    /// An emulator nobody can be looking at.
    pub windowless: bool,
    /// The device id, for the first process of a simulator.
    pub device: Option<String>,
    /// Simulator device ids its command line names; never leaves this machine.
    pub names: Vec<String>,
    /// It works on a simulator and doesn't name it by id.
    pub any_simulator: bool,
    /// An app somebody installed in a simulator, not one of the system's.
    pub installed_app: bool,
}

/// Whether `argv` is a filter given no file: it reads its input to the end, so without one it
/// waits for ever. Anything not surely that says no.
fn waits_for_input(base: &str, argv: &[&str]) -> bool {
    let args = argv.get(1..).unwrap_or_default();
    let operands = args.iter().filter(|a| !a.starts_with('-')).count();
    // `-n` and its like, joined ones (`-rn`) letter by letter.
    let short = |flags: &str| {
        args.iter().any(|a| {
            a.strip_prefix('-')
                .is_some_and(|f| !f.starts_with('-') && f.contains(|c| flags.contains(c)))
        })
    };
    let long = |flags: &[&str]| args.iter().any(|a| flags.iter().any(|f| a.starts_with(f)));
    match base {
        // A value apart from its flag (`head -n 5`) counts as a file: left alone.
        "cat" | "head" | "cut" | "sort" | "uniq" | "wc" | "tr" => operands == 0,
        "tail" => operands == 0 && !short("fF") && !long(&["--follow", "--retry"]),
        // One operand is the pattern, unless a flag holds that or where to look.
        "grep" | "rg" => {
            operands == 1
                && !short("efrR")
                && !long(&["--regexp", "--file", "--recursive", "--dereference"])
        }
        "jq" => operands == 1 && !short("fn") && !long(&["--from-file", "--null-input"]),
        _ => false,
    }
}

/// The folder of the file that `sh -c script` waits for, when the script ends in its only loop,
/// which just sleeps until that file is there, and the folder is a temporary one with a random name
/// (`.tmpXXXXXX`, `tmp.XXXXXX`): once gone, no other gets that name, and the file never comes.
fn waits_in(argv: &[&str]) -> Option<PathBuf> {
    let [_, "-c", script, ..] = argv else {
        return None;
    };
    // Something else may be what runs now: another loop, or another script in this one's place.
    let mut loops = 0;
    for word in script.split(|c: char| c.is_whitespace() || ";&|(){}`".contains(c)) {
        match word {
            "while" | "until" | "for" | "select" => loops += 1,
            "." | "source" | "exec" | "eval" | "trap" => return None,
            _ => {}
        }
    }
    if loops != 1 {
        return None;
    }
    let test = ["while [ ! -", "until [ -"]
        .iter()
        .find_map(|l| Some(script.split_once(l)?.1))?;
    let (file, rest) = test
        .strip_prefix(['e', 'f', 's'])?
        .strip_prefix(' ')?
        .split_once(" ]; do sleep ")?;
    let pause = rest.trim_end().strip_suffix("; done")?;
    let plain = |c: char| c.is_ascii_alphanumeric() || "/._-+".contains(c);
    if !file.chars().all(plain) || pause.parse::<f64>().is_err() {
        return None;
    }
    let temp = ["/tmp/", "/var/tmp/", "/var/folders/"];
    let at = file.strip_prefix("/private").unwrap_or(file);
    if !temp.iter().any(|t| at.starts_with(t)) {
        return None;
    }
    // The file itself is no folder.
    let folders = Path::new(file).parent()?.ancestors();
    folders
        .filter(|f| {
            let name = f.file_name().and_then(|n| n.to_str());
            name.is_some_and(random_name)
        })
        .last()
        .map(Path::to_owned)
}

/// Whether `name` is one a program drew for a temporary folder: as long as those are, and with
/// small and capital letters mixed as no word has them. A few drawn ones fail that; they stay.
fn random_name(name: &str) -> bool {
    let drawn = match (name.strip_prefix(".tmp"), name.strip_prefix("tmp.")) {
        (Some(d), _) if d.len() == 6 => d,
        (_, Some(d)) if matches!(d.len(), 6 | 8 | 10) => d,
        _ => return false,
    };
    drawn.bytes().all(|b| b.is_ascii_alphanumeric())
        && drawn.bytes().any(|b| b.is_ascii_lowercase())
        && drawn.bytes().skip(1).any(|b| b.is_ascii_uppercase())
}

/// A program's name as it may be reported: short, and nothing that could be an argument.
fn plain_name(path: &str) -> String {
    let base = path.rsplit('/').next().unwrap_or(path);
    let name: String = base
        .trim_start_matches('-')
        .chars()
        .take_while(|c| c.is_alphanumeric() || "._-+ ".contains(*c))
        .take(32)
        .collect();
    match name.split(" -").next().unwrap_or_default().trim() {
        "" => "unnamed".to_owned(),
        n => n.to_owned(),
    }
}

/// `exe` is the file the kernel runs. A program may write anything over its `argv`, its whole
/// command line as the name included, so only `exe` names it; `argv` (and the environment, for one variable) → what the process is.
pub(super) fn classify<'a>(
    exe: &str,
    argv: &[&str],
    mut env: impl Iterator<Item = &'a str>,
) -> What {
    let base = exe.rsplit('/').next().unwrap_or(exe);
    let has = |s: &str| argv.iter().any(|a| a.contains(s));
    let shell = matches!(base, "zsh" | "bash" | "sh" | "dash");
    let after = |flag: &str| {
        argv.iter()
            .position(|a| *a == flag)
            .and_then(|i| argv.get(i + 1))
            .map(|s| (*s).to_owned())
    };
    let mut detail = None;
    let mut warning = None;
    let avd = after("-avd").or_else(|| {
        argv.iter()
            .skip(1)
            .find_map(|a| a.strip_prefix('@'))
            .map(str::to_owned)
    });
    // Other virtual machines (colima, lima) run on qemu too.
    let kind = if base.starts_with("qemu-system") && avd.is_some() {
        detail = avd.map(|a| plain_name(&a));
        if software_gpu(argv) {
            warning = Some("draws on the CPU: started without -gpu host".to_owned());
        }
        "emulator"
    } else if base == "launchd_sim"
        || exe.contains(".simruntime/")
        || exe.contains("/CoreSimulator/")
    {
        // The simulator's first process names its device; the others are under it.
        if base == "launchd_sim" {
            detail = argv.iter().find_map(|a| simulator_id(a));
        }
        "ios simulator"
    } else if base == "java" && has("org.gradle.launcher.daemon.bootstrap.GradleDaemon") {
        "gradle daemon"
    } else if base == "java" && has("KotlinCompileDaemon") {
        "kotlin daemon"
    } else if base == "java" && has("Gradle Test Executor") {
        "gradle tests"
    } else if base == "claude" || exe.contains("/share/claude/") {
        "claude"
    } else if base.contains("chrome-headless") || base.contains("hrom") && has("--headless") {
        "headless chrome"
    } else if base.contains("hrome") || base.contains("hromium") {
        "chrome"
    } else if matches!(
        base,
        "cargo" | "rustc" | "clippy-driver" | "rustdoc" | "rust-analyzer"
    ) {
        "rust build"
    } else if matches!(
        base,
        "xcodebuild" | "swift-frontend" | "swiftc" | "SWBBuildService" | "clang" | "ld"
    ) {
        "xcode build"
    } else {
        ""
    };
    What {
        device: detail.clone().filter(|_| kind == "ios simulator"),
        names: simulators::named(argv),
        // A session's own prompt may speak of them.
        any_simulator: kind != "claude" && simulators::names_none(argv),
        installed_app: exe.contains("/data/Containers/Bundle/Application/"),
        kind: if kind.is_empty() {
            plain_name(exe)
        } else {
            kind.to_owned()
        },
        detail,
        session: env
            .find_map(|v| v.strip_prefix(SESSION_VAR))
            .filter(|s| s.len() <= 64 && s.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
            .map(str::to_owned),
        warning,
        waits_for_input: waits_for_input(base, argv),
        windowless: argv.contains(&"-no-window") || base.ends_with("-headless"),
        wrapper: shell && has("/shell-snapshots/"),
        waits_in: waits_in(argv).filter(|_| shell),
    }
}

/// An emulator that draws on the processor: without a window its default (`auto`) is a software
/// renderer, which takes several cores whenever the screen moves.
fn software_gpu(argv: &[&str]) -> bool {
    match argv
        .iter()
        .position(|a| *a == "-gpu")
        .and_then(|i| argv.get(i + 1))
    {
        Some(mode) => mode.starts_with("swiftshader") || matches!(*mode, "software" | "lavapipe"),
        None => argv.contains(&"-no-window"),
    }
}

/// The device's id in a `…/CoreSimulator/Devices/<id>/…` path.
fn simulator_id(arg: &str) -> Option<String> {
    let id = arg.split("/CoreSimulator/Devices/").nth(1)?;
    let id = id.split('/').next()?;
    (id.len() <= 64 && id.bytes().all(|b| b.is_ascii_hexdigit() || b == b'-'))
        .then(|| id.to_owned())
}

/// The project and worktree a folder belongs to. `repos` are the machine's checkouts by name.
pub(super) fn place(cwd: &Path, repos: &[(String, PathBuf)]) -> (Option<String>, Option<String>) {
    let s = cwd.to_string_lossy();
    let (root, tree) = match s.split_once("/.claude/worktrees/") {
        Some((root, rest)) => (
            PathBuf::from(root),
            rest.split('/')
                .next()
                .filter(|t| !t.is_empty())
                .map(str::to_owned),
        ),
        None => (cwd.to_owned(), None),
    };
    let named = repos
        .iter()
        .filter(|(_, p)| root.starts_with(p))
        .max_by_key(|(_, p)| p.as_os_str().len())
        .map(|(n, _)| n.clone());
    let project = named.or_else(|| {
        tree.as_ref()?;
        Some(root.file_name()?.to_string_lossy().into_owned())
    });
    (project, tree)
}

type Id = (u32, u64);

#[derive(Clone, Debug, Default, PartialEq, Eq, Hash)]
struct Key {
    kind: String,
    detail: Option<String>,
    device: Option<String>,
    project: Option<String>,
    worktree: Option<String>,
    session: Option<String>,
}

#[derive(Default)]
struct Held {
    mem: u64,
    procs: u32,
    oldest_ms: u64,
    pid: u32,
    warning: Option<String>,
    attached: bool,
}

/// Turns samples into [`Usage`].
#[derive(Default)]
pub(super) struct Meter {
    last: HashMap<Id, Proc>,
    /// By parent: time of children that ended, already counted while they ran, that its
    /// `child_ns` still has to show (it may reap them a sample later), and the
    /// samples left to wait for it: a parent that never reaps them would otherwise hide its
    /// later children.
    ended: HashMap<u32, (u64, usize)>,
    /// Seconds each step took, the cores' time all users took in it, and each group's.
    steps: VecDeque<(f64, Option<f64>, HashMap<Key, f64>)>,
}

impl Meter {
    /// `total_ns` is the processor time all users' processes took since the last sample.
    /// `None` until there are two samples to compare.
    pub(super) fn add(
        &mut self,
        procs: Vec<Proc>,
        elapsed: Duration,
        total_ns: Option<u64>,
        repos: &[(String, PathBuf)],
        now_ms: u64,
    ) -> Option<Usage> {
        let keys = keys(&procs, repos);
        let attached = attached(&procs);
        let first = self.last.is_empty();
        let ids: HashSet<Id> = procs.iter().map(|p| (p.pid, p.start_id)).collect();
        for (id, p) in &self.last {
            if !ids.contains(id) {
                let e = self.ended.entry(p.ppid).or_default();
                *e = (e.0 + p.cpu_ns + p.child_ns, WINDOW + 1);
            }
        }
        let alive: HashSet<u32> = procs.iter().map(|p| p.pid).collect();
        self.ended.retain(|pid, (_, left)| {
            *left -= 1;
            *left > 0 && alive.contains(pid)
        });
        // One that ran before the last sample but wasn't seen then: when it used its time is
        // not known.
        let new_since = now_ms.saturating_sub(elapsed.as_millis() as u64 + 1_000);
        let mut used: HashMap<Key, f64> = HashMap::new();
        let mut held: HashMap<Key, Held> = HashMap::new();
        for ((p, key), attached) in procs.iter().zip(&keys).zip(attached) {
            let before = self.last.get(&(p.pid, p.start_id));
            let (own_before, children_before) = match before {
                Some(b) => (b.cpu_ns, b.child_ns),
                None if p.started_ms >= new_since => (0, 0),
                None => (p.cpu_ns, p.child_ns),
            };
            let own = p.cpu_ns.saturating_sub(own_before);
            let mut children = p.child_ns.saturating_sub(children_before);
            if let Some((counted, _)) = self.ended.get_mut(&p.pid) {
                let known = children.min(*counted);
                children -= known;
                *counted -= known;
            }
            *used.entry(key.clone()).or_default() += (own + children) as f64 / 1e9;
            let h = held.entry(key.clone()).or_default();
            h.mem += p.mem_bytes;
            h.procs += 1;
            h.attached |= attached;
            if h.oldest_ms == 0 || p.started_ms < h.oldest_ms {
                h.oldest_ms = p.started_ms;
                h.pid = p.pid;
            }
            if h.warning.is_none() {
                h.warning.clone_from(&p.what.warning);
            }
        }
        self.last = procs
            .into_iter()
            .map(|p| ((p.pid, p.start_id), p))
            .collect();
        if first || elapsed.is_zero() {
            return None;
        }
        self.steps.push_back((
            elapsed.as_secs_f64(),
            total_ns.map(|n| n as f64 / 1e9),
            used,
        ));
        while self.steps.len() > WINDOW {
            self.steps.pop_front();
        }
        Some(self.usage(held, now_ms))
    }

    fn usage(&self, held: HashMap<Key, Held>, now_ms: u64) -> Usage {
        let secs: f64 = self.steps.iter().map(|s| s.0).sum();
        let mut time: HashMap<&Key, f64> = HashMap::new();
        for (_, _, used) in &self.steps {
            for (k, t) in used {
                *time.entry(k).or_default() += t;
            }
        }
        let seen: f64 = time.values().sum::<f64>() / secs;
        let total = self
            .steps
            .iter()
            .map(|s| s.1)
            .sum::<Option<f64>>()
            .map_or(seen, |t| (t / secs).max(seen));
        let mut groups: Vec<UsageGroup> = held
            .into_iter()
            .map(|(k, h)| UsageGroup {
                cores: time.get(&k).copied().unwrap_or(0.0) / secs,
                mem_bytes: h.mem,
                procs: h.procs,
                pid: h.pid,
                left_behind: false,
                attached: h.attached,
                age_secs: now_ms.saturating_sub(h.oldest_ms) / 1000,
                warning: h.warning,
                kind: k.kind,
                detail: k.detail,
                device: k.device,
                shared_with: Vec::new(),
                project: k.project,
                worktree: k.worktree,
                session: k.session,
            })
            .filter(|g| g.cores >= MIN_CORES || g.mem_bytes >= MIN_MEM)
            .collect();
        groups.sort_by(|a, b| {
            b.cores
                .total_cmp(&a.cores)
                .then(b.mem_bytes.cmp(&a.mem_bytes))
                .then_with(|| a.kind.cmp(&b.kind))
                .then_with(|| a.worktree.cmp(&b.worktree))
        });
        if groups.len() > MAX_GROUPS {
            // Keep the ones that hold the most memory too, however little they compute.
            let mut by_mem: Vec<u64> = groups.iter().map(|g| g.mem_bytes).collect();
            by_mem.sort_unstable_by(|a, b| b.cmp(a));
            let big = by_mem[MAX_GROUPS / 3];
            let mut room = MAX_GROUPS - groups.iter().filter(|g| g.mem_bytes > big).count();
            groups.retain(|g| {
                g.mem_bytes > big || {
                    let keep = room > 0;
                    room = room.saturating_sub(1);
                    keep
                }
            });
        }
        let shown: f64 = groups.iter().map(|g| g.cores).sum();
        Usage {
            cores: total,
            secs: secs.round() as u32,
            other_cores: (total - shown).max(0.0),
            groups,
        }
    }
}

/// Whether each process still runs under a live Claude Code process.
pub(super) fn attached(procs: &[Proc]) -> Vec<bool> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    procs
        .iter()
        .map(|p| {
            std::iter::successors(by_pid.get(&p.ppid), |q| by_pid.get(&q.ppid))
                .take(32)
                .any(|q| q.what.kind == "claude")
        })
        .collect()
}

/// The group each process counts toward. A process that says nothing about its session or
/// folder takes its parent's: a simulator's apps, a shell's commands.
fn keys(procs: &[Proc], repos: &[(String, PathBuf)]) -> Vec<Key> {
    let by_pid: HashMap<u32, &Proc> = procs.iter().map(|p| (p.pid, p)).collect();
    let up = |p: &Proc| -> Vec<&Proc> {
        let mut line = Vec::new();
        let mut at = p.ppid;
        while line.len() < 32 {
            match by_pid.get(&at) {
                Some(q) if at > 1 => {
                    line.push(*q);
                    at = q.ppid;
                }
                _ => break,
            }
        }
        line
    };
    procs
        .iter()
        .map(|p| {
            let line = up(p);
            // Everything in a simulator is that simulator, the app under test included.
            if let Some(sim) = std::iter::once(p)
                .chain(line.iter().copied())
                .find(|q| q.what.kind == "ios simulator" && q.what.detail.is_some())
            {
                return Key {
                    kind: sim.what.kind.clone(),
                    detail: sim.what.detail.clone(),
                    device: sim.what.device.clone(),
                    ..Key::default()
                };
            }
            let near = || std::iter::once(p).chain(line.iter().copied());
            let (project, worktree) = near()
                .filter_map(|q| q.cwd.as_deref())
                .map(|c| place(c, repos))
                .find(|(project, _)| project.is_some())
                .unwrap_or_default();
            // A browser's helpers don't say that it has no window.
            let headless =
                p.what.kind == "chrome" && line.iter().any(|q| q.what.kind == "headless chrome");
            Key {
                kind: if headless {
                    "headless chrome".to_owned()
                } else {
                    p.what.kind.clone()
                },
                detail: p.what.detail.clone(),
                device: None,
                project,
                worktree,
                session: near().find_map(|q| q.what.session.clone()),
            }
        })
        .collect()
}

/// Kinds a session starts for itself alone, which are safe to stop once it has gone. Anything
/// else may serve others whichever session started it: a build daemon, a database, `tmux`, the
/// virtual machine behind the containers.
pub const DISPOSABLE: [&str; 4] = ["emulator", SIMULATOR, "headless chrome", "gradle tests"];
pub const SIMULATOR: &str = "ios simulator";

/// Stands for the id of a session that uses a simulator and can't be named.
const UNNAMED: &str = "unnamed";

/// Says whose the simulators among the groups are.
fn name_users(usage: &mut Usage, users: &HashMap<String, Users>) {
    for g in &mut usage.groups {
        if let Some(u) = g.device.as_ref().and_then(|d| users.get(d)) {
            g.session.clone_from(&u.booted);
            g.shared_with = u.others.iter().cloned().collect();
            // A session in a terminal, say: no listing has it, so nothing says that all are over.
            if !u.unnamed.is_empty() {
                g.shared_with.push(UNNAMED.to_owned());
            }
        }
    }
}

/// How long a process's session must have been missing from the listing before the process
/// counts as left behind: a new session takes a moment to be listed.
const MISSING_FOR: Duration = Duration::from_secs(5 * 60);

/// Tells which groups a session left behind.
#[derive(Default)]
pub struct Owners {
    /// Since when each session something still runs for has been missing from the listing.
    missing: HashMap<String, Instant>,
}

impl Owners {
    /// Marks the groups whose session is none of `listed` (session id → the folder it works in),
    /// and gives a group that works in no project its session's: a build daemon moves to a
    /// folder of its own. A session of a profile this agent
    /// doesn't serve (`ours` says no) is never listed, so it says nothing; `complete` is
    /// whether every profile's sessions could be listed. Only [`DISPOSABLE`] kinds are
    /// marked, and nothing that still runs under a Claude Code process.
    pub fn mark(
        &mut self,
        usage: &mut Usage,
        listed: &HashMap<&str, &str>,
        repos: &[(String, PathBuf)],
        complete: bool,
        ours: impl Fn(&str) -> bool,
        now: Instant,
    ) {
        for g in usage.groups.iter_mut().filter(|g| g.project.is_none()) {
            let mut ids = g.session.iter().chain(&g.shared_with);
            if let Some(cwd) = ids.find_map(|id| listed.get(id.as_str())) {
                (g.project, g.worktree) = place(Path::new(cwd), repos);
            }
        }
        if !complete {
            return;
        }
        let mut seen = HashSet::new();
        for g in &mut usage.groups {
            let mut users = 0;
            let mut left = 0;
            for id in g.session.iter().chain(&g.shared_with) {
                users += 1;
                seen.insert(id.clone());
                if listed.contains_key(id.as_str()) {
                    self.missing.remove(id);
                    continue;
                }
                // Without a break: one that may be somebody's after all starts over.
                if !ours(id) {
                    self.missing.insert(id.clone(), now);
                    continue;
                }
                let since = *self.missing.entry(id.clone()).or_insert(now);
                left += usize::from(now.duration_since(since) >= MISSING_FOR);
            }
            // Whoever booted a simulator without saying so may still want it.
            let known = g.device.is_none() || g.session.is_some();
            g.left_behind = known
                && users > 0
                && left == users
                && !g.attached
                && DISPOSABLE.contains(&g.kind.as_str());
        }
        self.missing.retain(|id, _| seen.contains(id));
    }
}

impl Owners {
    /// The sessions missing for at least `long`.
    pub fn missing_for(&self, long: Duration, now: Instant) -> impl Iterator<Item = &str> {
        self.missing
            .iter()
            .filter(move |(_, since)| now.duration_since(**since) >= long)
            .map(|(id, _)| id.as_str())
    }
}

/// Whether session `id`, which isn't listed, is one of `profile_dirs`' and really over. A session
/// gets a new id from `/clear`, a resume or a compaction, and what it started before carries the
/// old one: with a session of the same folder that isn't over (`here`: id and working folder), it
/// may be that one's.
pub fn abandoned(profile_dirs: &[PathBuf], id: &str, here: &[(&str, &str)]) -> bool {
    use super::cleanup::live::{project_dir_name, MAX_PROJECT_DIR};
    let file = format!("{id}.jsonl");
    let mut folders = profile_dirs
        .iter()
        .flat_map(|d| {
            std::fs::read_dir(d.join("projects"))
                .into_iter()
                .flatten()
                .flatten()
        })
        .map(|p| p.path())
        .filter(|p| p.join(&file).is_file())
        .peekable();
    // Claude Code cuts long folder names, so compare what both are sure to have.
    let cut = |s: &str| s.chars().take(MAX_PROJECT_DIR).collect::<String>();
    folders.peek().is_some()
        && folders.all(|folder| {
            let name = folder.file_name().map(|n| cut(&n.to_string_lossy()));
            !here.iter().any(|(other, cwd)| {
                folder.join(format!("{other}.jsonl")).is_file()
                    || name.as_deref() == Some(&cut(&project_dir_name(Path::new(cwd))))
            })
        })
}

/// The sessions on this machine.
#[derive(Clone, Default)]
pub struct Here {
    /// Those running, by the pid of their Claude Code process.
    pub claudes: HashMap<u32, String>,
    /// Where each works, by id.
    pub folders: HashMap<String, String>,
}

/// The latest [`Usage`], kept by a thread of its own so that a slow look never holds up a report.
#[derive(Clone, Default)]
pub struct Watch {
    latest: Arc<Mutex<Option<Usage>>>,
    starts: Arc<Mutex<Option<Starts>>>,
    repos: Arc<Mutex<Vec<(String, PathBuf)>>>,
    /// `None` until the first listing.
    sessions: Arc<Mutex<Option<Here>>>,
    simulators: Arc<Mutex<Simulators>>,
}

/// Looks at this user's processes; one that is kept reads each command line once.
#[derive(Default)]
pub(super) struct Eyes(platform::Looker);

impl Eyes {
    pub fn look(&mut self) -> Vec<Proc> {
        self.0.look()
    }
}

/// Names the socket a process reads as its input, the same for every process that was handed
/// it; `None` when it isn't a socket. Claude Code gives the commands it runs one.
pub(super) fn stdin_id(pid: u32) -> Option<String> {
    platform::stdin_id(pid)
}

/// Whether what a process writes goes to a file or a terminal, known for sure. Into a pipe or a
/// socket it goes to another process, which may end or act when this one stops.
pub(super) fn feeds_nobody(pid: u32) -> bool {
    platform::feeds_nobody(pid)
}

impl Watch {
    /// Starts sampling; it ends once every clone of the watch is gone.
    /// Who uses which simulator is kept in `state_dir`.
    pub fn start(repos: Vec<(String, PathBuf)>, state_dir: &Path) -> Watch {
        let watch = Watch {
            simulators: Arc::new(Mutex::new(Simulators::load(state_dir))),
            ..Watch::default()
        };
        watch.set_repos(repos);
        let latest = Arc::downgrade(&watch.latest);
        let starts = watch.starts.clone();
        let repos = watch.repos.clone();
        let (sessions, simulators) = (watch.sessions.clone(), watch.simulators.clone());
        let started = std::thread::Builder::new()
            .name("usage".into())
            .spawn(move || {
                let mut meter = Meter::default();
                let mut pace = starts::Pace::default();
                let mut timer = starts::Timer::default();
                let mut looker = platform::Looker::default();
                let mut last: Option<(Instant, Option<u64>)> = None;
                loop {
                    let at = Instant::now();
                    let procs = looker.look();
                    let total = platform::total_ns();
                    let repos = repos.lock().unwrap_or_else(|e| e.into_inner()).clone();
                    let users = {
                        let here = sessions.lock().unwrap_or_else(|e| e.into_inner()).clone();
                        let mut s = simulators.lock().unwrap_or_else(|e| e.into_inner());
                        if let Some(h) = here {
                            s.note(&procs, &h.claudes, &h.folders);
                        }
                        s.users().clone()
                    };
                    let elapsed = last.map_or(Duration::ZERO, |(t, _)| at.duration_since(t));
                    let now_ms = crate::util::now_ms();
                    let young = starts::young(&procs, &keys(&procs, &repos), now_ms);
                    let pace = pace.add(timer.time(), elapsed, young);
                    *starts.lock().unwrap_or_else(|e| e.into_inner()) = pace;
                    let mut usage = meter.add(
                        procs,
                        elapsed,
                        total
                            .zip(last.and_then(|l| l.1))
                            .map(|(now, then)| now.saturating_sub(then)),
                        &repos,
                        now_ms,
                    );
                    if let Some(u) = &mut usage {
                        name_users(u, &users);
                    }
                    last = Some((at, total));
                    let Some(slot) = latest.upgrade() else { return };
                    *slot.lock().unwrap_or_else(|e| e.into_inner()) = usage;
                    drop(slot);
                    std::thread::sleep(EVERY);
                }
            });
        if let Err(e) = started {
            tracing::warn!("can't watch what uses this machine: {e}");
        }
        watch
    }

    /// The machine's checkouts now; one may be cloned at any time.
    pub fn set_repos(&self, repos: Vec<(String, PathBuf)>) {
        *self.repos.lock().unwrap_or_else(|e| e.into_inner()) = repos;
    }

    pub fn set_sessions(&self, here: Here) {
        *self.sessions.lock().unwrap_or_else(|e| e.into_inner()) = Some(here);
    }

    /// Who used each booted simulator.
    pub fn simulators(&self) -> Arc<Mutex<Simulators>> {
        self.simulators.clone()
    }

    /// How quickly this machine starts a program; `None` until measured.
    pub fn starts(&self) -> Option<Starts> {
        let starts = self.starts.lock().unwrap_or_else(|e| e.into_inner());
        starts.clone()
    }

    /// With `secs` 0 until there is something to say.
    pub fn latest(&self) -> Usage {
        self.latest
            .lock()
            .unwrap_or_else(|e| e.into_inner())
            .clone()
            .unwrap_or_default()
    }
}

/// How young a process may be when its command line is kept: one just forked still shows its
/// parent's. One that becomes another program later is noticed by its short name.
const SETTLED_MS: u64 = 2_000;

/// What each process is, with the kernel's short name it had when that was read.
type Known = HashMap<Id, (String, What)>;

#[cfg(target_os = "macos")]
mod platform {
    use super::*;
    use std::mem::{size_of, zeroed};

    #[derive(Default)]
    pub struct Looker {
        pub(super) known: Known,
        /// Simulators' names by device id.
        devices: HashMap<String, String>,
    }

    impl Looker {
        /// This user's processes; others' can't be read and show up only in the total.
        pub fn look(&mut self) -> Vec<Proc> {
            let now = crate::util::now_ms();
            let mut known = HashMap::new();
            let mut out = Vec::new();
            for pid in pids() {
                let Some((ppid, started_ms, name)) = parent_and_start(pid) else {
                    continue;
                };
                let Some((cpu_ns, child_ns, mem_bytes)) = times(pid) else {
                    continue;
                };
                let id = (pid as u32, started_ms);
                let what = match self.known.remove(&id) {
                    Some((n, w)) if n == name => w,
                    _ => self.what(pid),
                };
                if now.saturating_sub(started_ms) > SETTLED_MS {
                    known.insert(id, (name, what.clone()));
                }
                out.push(Proc {
                    pid: id.0,
                    ppid,
                    started_ms,
                    start_id: id.1,
                    cpu_ns,
                    child_ns,
                    mem_bytes,
                    cwd: cwd(pid),
                    what,
                });
            }
            self.known = known;
            out
        }

        fn what(&mut self, pid: i32) -> What {
            let Some(buf) = args(pid) else {
                return What {
                    kind: "unnamed".into(),
                    ..What::default()
                };
            };
            let (exe, argv, env) = split_args(&buf);
            let mut what = classify(exe, &argv, env);
            if what.kind == "ios simulator" {
                if let Some(id) = &what.detail {
                    let name = self
                        .devices
                        .entry(id.clone())
                        .or_insert_with(|| device_name(id).unwrap_or_else(|| id.clone()));
                    what.detail = Some(name.clone());
                }
            }
            what
        }
    }

    fn device_name(id: &str) -> Option<String> {
        let plist = crate::config::home_dir()?
            .join("Library/Developer/CoreSimulator/Devices")
            .join(id)
            .join("device.plist");
        let out = std::process::Command::new("/usr/bin/plutil")
            .args(["-extract", "name", "raw", "-o", "-"])
            .arg(plist)
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        let name = String::from_utf8(out.stdout).ok()?.trim().to_owned();
        (out.status.success() && !name.is_empty()).then(|| plain_name(&name))
    }

    fn pids() -> Vec<i32> {
        // SAFETY: a null buffer asks for the count.
        let n = unsafe { libc::proc_listallpids(std::ptr::null_mut(), 0) };
        let mut buf = vec![0i32; usize::try_from(n).unwrap_or(0) + 64];
        // SAFETY: `buf` is writable for the bytes given.
        let n = unsafe {
            libc::proc_listallpids(
                buf.as_mut_ptr().cast(),
                (buf.len() * size_of::<i32>()) as libc::c_int,
            )
        };
        buf.truncate(usize::try_from(n).unwrap_or(0));
        buf.retain(|p| *p > 0);
        buf
    }

    /// `proc_pidinfo` into a `T`; `None` when it can't be read whole.
    fn info<T>(pid: i32, flavor: libc::c_int) -> Option<T> {
        // SAFETY: the callers' `T` are plain C structs, for which all zeroes is a value.
        let mut out: T = unsafe { zeroed() };
        let size = size_of::<T>() as libc::c_int;
        // SAFETY: `out` is writable for `size` bytes.
        let n = unsafe { libc::proc_pidinfo(pid, flavor, 0, (&mut out as *mut T).cast(), size) };
        (n == size).then_some(out)
    }

    fn parent_and_start(pid: i32) -> Option<(u32, u64, String)> {
        let b: libc::proc_bsdinfo = info(pid, libc::PROC_PIDTBSDINFO)?;
        Some((
            b.pbi_ppid,
            b.pbi_start_tvsec * 1000 + b.pbi_start_tvusec / 1000,
            b.pbi_comm
                .iter()
                .take_while(|c| **c != 0)
                .map(|c| *c as u8 as char)
                .collect(),
        ))
    }

    fn cwd(pid: i32) -> Option<PathBuf> {
        use std::os::unix::ffi::OsStrExt;
        let v: libc::proc_vnodepathinfo = info(pid, libc::PROC_PIDVNODEPATHINFO)?;
        let path = &v.pvi_cdir.vip_path;
        // SAFETY: `vip_path` is a plain array of bytes, seen as one flat run of them.
        let bytes = unsafe {
            std::slice::from_raw_parts(path.as_ptr().cast::<u8>(), std::mem::size_of_val(path))
        };
        let end = bytes.iter().position(|b| *b == 0)?;
        (end > 0).then(|| PathBuf::from(std::ffi::OsStr::from_bytes(&bytes[..end])))
    }

    /// `(own, ended children's, memory)`; the memory is the footprint Activity Monitor shows,
    /// which counts pages shared between processes once.
    fn times(pid: i32) -> Option<(u64, u64, u64)> {
        // SAFETY: a plain C struct, for which all zeroes is a value.
        let mut r: libc::rusage_info_v2 = unsafe { zeroed() };
        // SAFETY: `r` is the struct the flavor writes.
        let rc = unsafe {
            libc::proc_pid_rusage(
                pid,
                libc::RUSAGE_INFO_V2,
                (&mut r as *mut libc::rusage_info_v2).cast(),
            )
        };
        (rc == 0).then(|| {
            (
                ticks_to_ns(r.ri_user_time + r.ri_system_time),
                ticks_to_ns(r.ri_child_user_time + r.ri_child_system_time),
                r.ri_phys_footprint,
            )
        })
    }

    /// The kernel counts in its own ticks, which aren't nanoseconds on Apple silicon.
    // `libc` points to the `mach2` crate for this; not worth a dependency.
    #[allow(deprecated)]
    fn ticks_to_ns(ticks: u64) -> u64 {
        static BASE: std::sync::OnceLock<(u32, u32)> = std::sync::OnceLock::new();
        let (numer, denom) = *BASE.get_or_init(|| {
            // SAFETY: a plain C struct, written by the call.
            let mut b: libc::mach_timebase_info = unsafe { zeroed() };
            let rc = unsafe { libc::mach_timebase_info(&mut b) };
            if rc == 0 && b.denom > 0 {
                (b.numer, b.denom)
            } else {
                (1, 1)
            }
        });
        (u128::from(ticks) * u128::from(numer) / u128::from(denom)) as u64
    }

    pub fn stdin_id(pid: u32) -> Option<String> {
        let (kind, id) = descriptor(pid, "0")?;
        id.filter(|_| kind == "unix")
    }

    pub fn feeds_nobody(pid: u32) -> bool {
        let kind = descriptor(pid, "1").map(|(kind, _)| kind);
        kind.is_some_and(|k| matches!(k.as_str(), "CHR" | "REG"))
    }

    /// What descriptor `n` is, and which one. Asked rarely (of a process that has waited long), so
    /// `lsof` may answer it.
    fn descriptor(pid: u32, n: &str) -> Option<(String, Option<String>)> {
        let out = std::process::Command::new("/usr/sbin/lsof")
            .args(["-w", "-n", "-P", "-a", "-d", n, "-Ftd", "-p"])
            .arg(pid.to_string())
            .stdin(std::process::Stdio::null())
            .output()
            .ok()?;
        let out = String::from_utf8_lossy(&out.stdout).into_owned();
        let field = |f: char| {
            let mut lines = out.lines();
            lines.find_map(|l| l.strip_prefix(f)).map(str::to_owned)
        };
        Some((field('t')?, field('d')))
    }

    /// The raw `KERN_PROCARGS2` block of a process of this user.
    fn args(pid: i32) -> Option<Vec<u8>> {
        static MAX: std::sync::OnceLock<usize> = std::sync::OnceLock::new();
        let max = *MAX.get_or_init(|| {
            // SAFETY: only reads a system limit.
            let n = unsafe { libc::sysconf(libc::_SC_ARG_MAX) };
            usize::try_from(n).unwrap_or(1 << 20)
        });
        let mut mib = [libc::CTL_KERN, libc::KERN_PROCARGS2, pid];
        let mut buf = vec![0u8; max];
        let mut len = buf.len();
        // SAFETY: `mib` has three names; `buf`/`len` describe a writable buffer.
        let rc = unsafe {
            libc::sysctl(
                mib.as_mut_ptr(),
                3,
                buf.as_mut_ptr().cast(),
                &mut len,
                std::ptr::null_mut(),
                0,
            )
        };
        buf.truncate(len);
        (rc == 0).then_some(buf)
    }

    /// Processor time of the whole machine since it started, all users'. The kernel's counters
    /// are 32-bit and wrap after some weeks, so it is added up from the steps.
    pub fn total_ns() -> Option<u64> {
        static SUM: Mutex<Option<([u32; 3], u64)>> = Mutex::new(None);
        let mut ticks = [0u32; libc::HOST_CPU_LOAD_INFO_COUNT as usize];
        let mut n = libc::HOST_CPU_LOAD_INFO_COUNT;
        // The port is one per task and kept: asking again would leak a reference each time.
        static HOST: std::sync::OnceLock<libc::mach_port_t> = std::sync::OnceLock::new();
        #[allow(deprecated)]
        let host = *HOST.get_or_init(|| unsafe { libc::mach_host_self() });
        // SAFETY: `ticks` holds the `n` integers the flavor writes.
        let rc = unsafe {
            libc::host_statistics64(
                host,
                libc::HOST_CPU_LOAD_INFO,
                ticks.as_mut_ptr().cast(),
                &mut n,
            )
        };
        if rc != 0 {
            return None;
        }
        // user, system, (idle), nice
        let now = [ticks[0], ticks[1], ticks[3]];
        let hz = u64::try_from(unsafe { libc::sysconf(libc::_SC_CLK_TCK) })
            .ok()
            .filter(|h| *h > 0)?;
        let mut sum = SUM.lock().unwrap_or_else(|e| e.into_inner());
        let total = sum.map_or(0, |(then, t)| {
            t + now
                .iter()
                .zip(then)
                .map(|(a, b)| u64::from(a.wrapping_sub(b)))
                .sum::<u64>()
        });
        *sum = Some((now, total));
        Some(total * (1_000_000_000 / hz))
    }
}

/// `KERN_PROCARGS2`: argc, the program's path, padding, then argc arguments and the environment,
/// each ended by a zero byte.
#[cfg(any(target_os = "macos", test))]
fn split_args(buf: &[u8]) -> (&str, Vec<&str>, impl Iterator<Item = &str>) {
    let argc = buf
        .get(..4)
        .and_then(|b| b.try_into().ok())
        .map_or(0, i32::from_ne_bytes);
    let rest = buf.get(4..).unwrap_or_default();
    let path = rest.iter().position(|b| *b == 0).unwrap_or(rest.len());
    let (exe, rest) = rest.split_at(path);
    let pad = rest.iter().position(|b| *b != 0).unwrap_or(rest.len());
    let mut words = rest[pad..]
        .split(|b| *b == 0)
        .map(|w| std::str::from_utf8(w).unwrap_or_default());
    let argv = words
        .by_ref()
        .take(usize::try_from(argc).unwrap_or(0))
        .collect();
    (std::str::from_utf8(exe).unwrap_or_default(), argv, words)
}

#[cfg(not(target_os = "macos"))]
mod platform {
    use super::*;

    #[derive(Default)]
    pub struct Looker {
        pub(super) known: Known,
    }

    impl Looker {
        pub fn look(&mut self) -> Vec<Proc> {
            let now = crate::util::now_ms();
            // SAFETY: only reads this process's user id and system constants.
            let (uid, hz, page) = unsafe {
                (
                    libc::getuid(),
                    libc::sysconf(libc::_SC_CLK_TCK).max(1) as u64,
                    libc::sysconf(libc::_SC_PAGESIZE).max(1) as u64,
                )
            };
            let boot_ms = std::fs::read_to_string("/proc/stat")
                .ok()
                .and_then(|s| {
                    s.lines()
                        .find_map(|l| l.strip_prefix("btime "))?
                        .trim()
                        .parse::<u64>()
                        .ok()
                })
                .unwrap_or(0)
                * 1000;
            let mut known = HashMap::new();
            let mut out = Vec::new();
            for e in std::fs::read_dir("/proc").into_iter().flatten().flatten() {
                use std::os::unix::fs::MetadataExt;
                let Some(pid) = e.file_name().to_str().and_then(|n| n.parse::<u32>().ok()) else {
                    continue;
                };
                if e.metadata().map_or(true, |m| m.uid() != uid) {
                    continue;
                }
                let dir = e.path();
                let Some(st) = std::fs::read_to_string(dir.join("stat"))
                    .ok()
                    .and_then(|s| parse_stat(&s))
                else {
                    continue;
                };
                let started_ms = boot_ms + st.start_ticks * 1000 / hz;
                let id = (pid, st.start_ticks);
                let name = st.name;
                let what = match self.known.remove(&id) {
                    Some((n, w)) if n == name => w,
                    _ => what(&dir, &name),
                };
                if now.saturating_sub(started_ms) > SETTLED_MS {
                    known.insert(id, (name, what.clone()));
                }
                let ns = |ticks: u64| ticks * (1_000_000_000 / hz);
                out.push(Proc {
                    pid,
                    ppid: st.ppid,
                    started_ms,
                    start_id: id.1,
                    cpu_ns: ns(st.own_ticks),
                    child_ns: ns(st.child_ticks),
                    mem_bytes: st.rss_pages * page,
                    cwd: std::fs::read_link(dir.join("cwd")).ok(),
                    what,
                });
            }
            self.known = known;
            out
        }
    }

    pub fn stdin_id(pid: u32) -> Option<String> {
        let link = std::fs::read_link(format!("/proc/{pid}/fd/0")).ok()?;
        let link = link.to_string_lossy();
        link.starts_with("socket:").then(|| link.into_owned())
    }

    pub fn feeds_nobody(pid: u32) -> bool {
        use std::os::unix::fs::FileTypeExt;
        let kind = std::fs::metadata(format!("/proc/{pid}/fd/1")).map(|m| m.file_type());
        kind.is_ok_and(|k| k.is_char_device() || k.is_file())
    }

    fn what(dir: &Path, name: &str) -> What {
        // Gone from disk since (an upgrade): the kernel adds that to the path.
        let exe = std::fs::read_link(dir.join("exe"))
            .map(|p| {
                p.to_string_lossy()
                    .trim_end_matches(" (deleted)")
                    .to_owned()
            })
            .unwrap_or_else(|_| name.to_owned());
        let read = |f: &str| std::fs::read(dir.join(f)).unwrap_or_default();
        let (args, env) = (read("cmdline"), read("environ"));
        let words = |b: &[u8]| -> Vec<String> {
            b.split(|c| *c == 0)
                .filter(|w| !w.is_empty())
                .map(|w| String::from_utf8_lossy(w).into_owned())
                .collect()
        };
        let args = words(&args);
        let argv: Vec<&str> = args.iter().map(String::as_str).collect();
        let env = words(&env);
        classify(&exe, &argv, env.iter().map(String::as_str))
    }

    pub fn total_ns() -> Option<u64> {
        let stat = std::fs::read_to_string("/proc/stat").ok()?;
        // SAFETY: only reads a system constant.
        let hz = unsafe { libc::sysconf(libc::_SC_CLK_TCK) }.max(1) as u64;
        parse_busy_ticks(&stat).map(|t| t * (1_000_000_000 / hz))
    }
}

#[cfg(any(not(target_os = "macos"), test))]
#[derive(Debug, PartialEq)]
struct Stat {
    name: String,
    ppid: u32,
    own_ticks: u64,
    child_ticks: u64,
    start_ticks: u64,
    rss_pages: u64,
}

/// `/proc/<pid>/stat`; the program's name (second field) may hold spaces and brackets.
#[cfg(any(not(target_os = "macos"), test))]
fn parse_stat(s: &str) -> Option<Stat> {
    let (head, rest) = s.rsplit_once(") ")?;
    let f: Vec<&str> = rest.split_whitespace().collect();
    // `f[0]` is the third field, the state.
    let n = |field: usize| f.get(field - 3)?.parse::<u64>().ok();
    Some(Stat {
        name: head.split_once('(')?.1.to_owned(),
        ppid: u32::try_from(n(4)?).ok()?,
        own_ticks: n(14)? + n(15)?,
        child_ticks: n(16)? + n(17)?,
        start_ticks: n(22)?,
        rss_pages: n(24)?,
    })
}

/// `/proc/stat`'s first line → ticks not idle: user, nice, system, irq, softirq, steal.
#[cfg(any(not(target_os = "macos"), test))]
fn parse_busy_ticks(s: &str) -> Option<u64> {
    let f: Vec<u64> = s
        .lines()
        .next()?
        .strip_prefix("cpu ")?
        .split_whitespace()
        .map_while(|n| n.parse().ok())
        .collect();
    let at = |i: usize| f.get(i).copied().unwrap_or(0);
    (f.len() >= 4).then(|| at(0) + at(1) + at(2) + at(5) + at(6) + at(7))
}

#[cfg(test)]
#[path = "usage/tests.rs"]
mod tests;
