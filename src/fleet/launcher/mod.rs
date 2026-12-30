//! What launchd or systemd starts for the fleet agent: `pooltime agent launch`, which runs the
//! agent (`pooltime agent run`) from one of two slots and falls back to the other.
//!
//! - **Its own file never changes** with a release, so launchd, which can hold a job to one exact
//!   binary, never finds another there.
//! - **An update** puts the new version in a slot and asks for it. It starts on standby beside the
//!   agent that runs: config loaded, signed in to the server, nothing changed. Then the old agent
//!   exits and the new one is told to be the agent, on trial, while the old version waits on
//!   standby. A report the server accepts ends the trial. A crash, or 3 minutes in which the
//!   server answers the old version but hears nothing from the new one, brings the old one back.
//! - **Later**, a version that exits 5 times in a row right after its start is replaced by the one
//!   before it.
//!
//! It holds no fleet logic, no token and no network code: [`state`] decides, [`proto`] is what is
//! said, [`slots`] what is on disk, and this module runs the processes. [`adopt`] moves a service
//! from before the launcher onto it.

pub mod adopt;
pub mod proto;
pub mod slots;
pub mod state;

use std::collections::HashMap;
use std::io::Write;
use std::os::fd::AsRawFd;
use std::os::unix::net::UnixStream;
use std::os::unix::process::ExitStatusExt;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::{Duration, Instant};

use anyhow::Context;
use tokio::io::{AsyncBufReadExt, BufReader};
use tokio::signal::unix::{signal, SignalKind};
use tokio::sync::mpsc;

use proto::{FromWorker, ToWorker};
use slots::{Now, Slots};
use state::{Do, Event, Exit, Id, Machine, Timing};

/// The exit code of an agent that can't run for a reason another version would share: its config
/// can't be read, or another agent runs here.
pub const NOT_ITS_FAULT: i32 = 75;

/// The first release whose agent the launcher can run.
pub const FIRST_RELEASE: &str = "1.70.0";

/// How long to read on for what a worker said before it exited.
const LAST_WORDS: Duration = Duration::from_secs(1);

struct Child {
    pid: i32,
    ctl: UnixStream,
}

/// Run the agent from its slot until told to stop. `command`: the installed binary, for when no
/// slot is left.
pub async fn run(fleet: &Path, command: Option<&Path>, timing: Timing) -> anyhow::Result<()> {
    let mut term = signal(SignalKind::terminate())?;
    let mut int = signal(SignalKind::interrupt())?;
    let mut hup = signal(SignalKind::hangup())?;
    crate::fsutil::create_private_dir(fleet)?;
    let Some(_lock) = crate::fsutil::FileLock::try_acquire(&fleet.join("launcher.lock"))? else {
        anyhow::bail!("another launcher runs for {}", fleet.display());
    };
    if let Err(e) = Slots::take_next(fleet) {
        tracing::warn!("launcher: what was installed last isn't taken: {e:#}");
    }
    let slots = match Slots::found(fleet) {
        Some(s) => with_command(fleet, s, command),
        None => from_command(fleet, command)?,
    };
    // A full disk is no reason to run nothing.
    if let Err(e) = slots.save(fleet) {
        tracing::error!("launcher: {e:#}");
    }
    tracing::info!(
        current = %slots.current, previous = slots.previous.as_deref().unwrap_or("none"),
        trial = slots.trial.as_deref().unwrap_or("none"), "launcher: started"
    );
    let (tx, mut rx) = mpsc::unbounded_channel();
    let mut children: HashMap<Id, Child> = HashMap::new();
    let (mut machine, mut todo) = Machine::new(slots, timing, Instant::now());
    let mut said = Now::default();
    loop {
        for d in todo {
            match d {
                // Gone from under it: started again, the launcher takes what is there.
                Do::Start(_, v)
                    if (v == machine.slots.current || Some(&v) == machine.slots.trial.as_ref())
                        && !slots::slot_bin(fleet, &v).is_file() =>
                {
                    anyhow::bail!("the slot of {v} is gone; starting again with what is there");
                }
                Do::Start(id, version) => match start(fleet, id, &version, &tx) {
                    Ok(c) => {
                        tracing::info!(%version, pid = c.pid, "launcher: agent started");
                        children.insert(id, c);
                    }
                    Err(e) => {
                        let _ = tx.send(Event::Exited(
                            id,
                            Exit {
                                blameless: false,
                                text: format!("could not start it: {e:#}"),
                            },
                        ));
                    }
                },
                Do::Tell(id, m) => tell(&children, id, &m),
                Do::Term(id) => kill(&children, id, libc::SIGTERM),
                Do::Kill(id) => kill(&children, id, libc::SIGKILL),
                Do::Save => {
                    if let Err(e) = machine.slots.save(fleet) {
                        tracing::error!("launcher: {e:#}");
                    }
                    machine.slots.prune(fleet);
                }
                Do::Quit => {
                    tracing::info!("launcher: stopped");
                    return Ok(());
                }
            }
        }
        let active = machine.active();
        let now = Now {
            pid: std::process::id(),
            version: env!("CARGO_PKG_VERSION").into(),
            worker: active
                .and_then(|(id, ..)| children.get(&id))
                .and_then(|c| u32::try_from(c.pid).ok()),
            worker_version: active.map(|(_, v, _)| v.to_owned()).unwrap_or_default(),
            heard: active.is_some_and(|(.., heard)| heard),
        };
        if now != said {
            if let Err(e) = now.save(fleet) {
                tracing::warn!("launcher: {e:#}");
            }
            said = now;
        }
        let ev = tokio::select! {
            Some(ev) = rx.recv() => ev,
            _ = term.recv() => Event::Stop,
            _ = int.recv() => Event::Stop,
            _ = hup.recv() => Event::Stop,
            _ = tokio::time::sleep(Duration::from_secs(1)), if machine.waits() => Event::Tick,
        };
        if let Event::Exited(id, _) = &ev {
            children.remove(id);
        }
        todo = machine.on(ev, Instant::now());
    }
}

/// A newer version installed by hand (updates may be off) is put on trial, unless it didn't work
/// here before.
fn with_command(fleet: &Path, mut s: Slots, command: Option<&Path>) -> Slots {
    let Some((bin, new)) = command
        .and_then(|c| c.canonicalize().ok())
        .and_then(|b| Some((b.clone(), crate::release::probe_version(&b)?)))
    else {
        return s;
    };
    let v = new.to_string();
    let runs = s.trial.as_ref().unwrap_or(&s.current);
    let newer = crate::version::Version::parse(runs).is_some_and(|r| new > r);
    if !newer || s.refused.contains_key(&v) {
        return s;
    }
    match slots::fill(fleet, &v, &bin, &bin) {
        Ok(()) => {
            tracing::info!(version = %v, "launcher: a newer version is installed; trying it");
            s.trial = Some(v);
        }
        Err(e) => tracing::warn!("launcher: {v} is installed, but can't be tried: {e:#}"),
    }
    s
}

/// A slot made from the installed binary.
fn from_command(fleet: &Path, command: Option<&Path>) -> anyhow::Result<Slots> {
    let bin = command
        .map(Path::to_path_buf)
        .context("no version of pooltime to run: pooltime agent service install")?;
    let bin = bin
        .canonicalize()
        .with_context(|| format!("find {}", bin.display()))?;
    let v = crate::release::probe_version(&bin)
        .with_context(|| format!("{} does not run", bin.display()))?
        .to_string();
    slots::fill(fleet, &v, &bin, &bin)?;
    Ok(Slots {
        current: v,
        refused: Slots::load(fleet).unwrap_or_default().refused,
        ..Default::default()
    })
}

fn tell(children: &HashMap<Id, Child>, id: Id, m: &ToWorker) {
    if let Some(c) = children.get(&id) {
        if let Err(e) = (&c.ctl).write_all(m.line().as_bytes()) {
            tracing::warn!(pid = c.pid, "launcher: could not reach the agent: {e}");
        }
    }
}

fn kill(children: &HashMap<Id, Child>, id: Id, sig: libc::c_int) {
    if let Some(c) = children.get(&id).filter(|c| c.pid > 0) {
        // SAFETY: plain kill(2) on a child that hasn't been taken out of `children` yet.
        unsafe {
            libc::kill(c.pid, sig);
        }
    }
}

fn start(
    fleet: &Path,
    id: Id,
    version: &str,
    tx: &mpsc::UnboundedSender<Event>,
) -> anyhow::Result<Child> {
    // Both ends are close-on-exec; the child makes its own copy of its end inheritable.
    let (ours, theirs) = UnixStream::pair()?;
    let fd = theirs.as_raw_fd();
    let bin: PathBuf = slots::slot_bin(fleet, version);
    let mut cmd = tokio::process::Command::new(&bin);
    cmd.args(["agent", "run", "--control-fd", &fd.to_string()])
        .stdin(Stdio::null());
    // SAFETY: only fcntl, which is async-signal-safe.
    unsafe {
        cmd.pre_exec(move || crate::supervisor::inherit(fd));
    }
    let mut child = cmd
        .spawn()
        .with_context(|| format!("run {}", bin.display()))?;
    drop(theirs);
    let pid = child.id().and_then(|p| i32::try_from(p).ok()).unwrap_or(0);
    let reader = ours.try_clone()?;
    reader.set_nonblocking(true)?;
    let reader = tokio::net::UnixStream::from_std(reader)?;
    let tx = tx.clone();
    tokio::spawn(async move {
        let mut lines = BufReader::new(reader).lines();
        let mut open = true;
        let status = loop {
            tokio::select! {
                l = lines.next_line(), if open => match l {
                    Ok(Some(l)) => hear(&tx, id, &l),
                    _ => open = false,
                },
                st = child.wait() => break st,
            }
        };
        // What it said last counts (that it switches), and may not have been read yet.
        let rest = async {
            while let Ok(Some(l)) = lines.next_line().await {
                hear(&tx, id, &l);
            }
        };
        if open {
            let _ = tokio::time::timeout(LAST_WORDS, rest).await;
        }
        let exit = match status {
            Ok(s) => Exit {
                blameless: s.success()
                    || s.code() == Some(NOT_ITS_FAULT)
                    || s.signal() == Some(libc::SIGTERM),
                text: s.to_string(),
            },
            Err(e) => Exit {
                blameless: true,
                text: format!("wait failed: {e}"),
            },
        };
        let _ = tx.send(Event::Exited(id, exit));
    });
    Ok(Child { pid, ctl: ours })
}

fn hear(tx: &mpsc::UnboundedSender<Event>, id: Id, line: &str) {
    if let Some(m) = FromWorker::parse(line) {
        let _ = tx.send(Event::Said(id, m));
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    /// An agent as a shell script. `$V` is its version, `$LOG` where it says what it is.
    /// `standby` runs first, `active` once it is told to be the agent.
    const AGENT: &str = r#"#!/bin/bash
fd=$4
say() { echo "$1" >&$fd; }
log() { echo "$1" >> "$LOG"; }
trap 'exit 0' TERM
STANDBY
while read -r -u $fd line; do
  case "$line" in
    active) log "active $V"; ACTIVE ;;
    ready*) log "hands over $V"; say switch; exit 0 ;;
    failed*) log "$line" ;;
  esac
done
"#;
    const READY: &str = "say \"ready $V\"";
    /// Tells the server, and tries version 2 the first time.
    const OLD: &str =
        "say heard; [ -e \"$LOG.tried\" ] || { : > \"$LOG.tried\"; say 'try 2.0.0'; }";

    struct Rig {
        dir: tempfile::TempDir,
    }

    impl Rig {
        /// A launcher that runs version 1.0.0, which hands over to a 2.0.0 made of these.
        fn new(standby: &str, active: &str) -> Rig {
            let dir = tempfile::tempdir().unwrap();
            Self::agent(dir.path(), "1.0.0", READY, OLD);
            Self::agent(dir.path(), "2.0.0", standby, active);
            Slots {
                current: "1.0.0".into(),
                ..Default::default()
            }
            .save(dir.path())
            .unwrap();
            Self::launch(dir.path());
            Rig { dir }
        }

        fn launch(dir: &Path) {
            let timing = Timing {
                boot: Duration::from_secs(2),
                trial: Duration::from_secs(2),
                quick: Duration::from_secs(60),
                crashes: 2,
                end: Duration::from_secs(1),
            };
            let dir = dir.to_path_buf();
            tokio::spawn(async move { run(&dir, None, timing).await });
        }

        fn agent(dir: &Path, v: &str, standby: &str, active: &str) {
            let log = dir.join("log");
            let body = AGENT
                .replace("STANDBY", standby)
                .replace("ACTIVE", active)
                .replacen('\n', &format!("\nV={v}\nLOG='{}'\n", log.display()), 1);
            let at = slots::slot_bin(dir, v);
            std::fs::create_dir_all(at.parent().unwrap()).unwrap();
            std::fs::write(&at, body).unwrap();
            std::fs::set_permissions(&at, std::fs::Permissions::from_mode(0o755)).unwrap();
        }

        /// The log, once it has `n` lines.
        async fn log(&self, n: usize) -> Vec<String> {
            for _ in 0..200 {
                let l = self.lines();
                if l.len() >= n {
                    return l;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("only {:?}", self.lines());
        }

        fn lines(&self) -> Vec<String> {
            std::fs::read_to_string(self.dir.path().join("log"))
                .unwrap_or_default()
                .lines()
                .map(str::to_owned)
                .collect()
        }

        /// The slots once `f` holds for them.
        async fn slots(&self, f: impl Fn(&Slots) -> bool) -> Slots {
            for _ in 0..200 {
                if let Some(s) = Slots::load(self.dir.path()).filter(|s| f(s)) {
                    return s;
                }
                tokio::time::sleep(Duration::from_millis(100)).await;
            }
            panic!("{:?} {:?}", Slots::load(self.dir.path()), self.lines());
        }
    }

    #[tokio::test]
    async fn a_good_version_takes_over_and_stays() {
        let r = Rig::new(READY, "say heard");
        let s = r.slots(|s| s.current == "2.0.0").await;
        assert_eq!(s.previous.as_deref(), Some("1.0.0"));
        assert_eq!(
            r.lines()[..3],
            ["active 1.0.0", "hands over 1.0.0", "active 2.0.0"]
        );
        let now = Now::load(r.dir.path()).unwrap();
        assert!(now.heard && now.worker.is_some());
        assert_eq!(now.worker_version, "2.0.0");
    }

    #[tokio::test]
    async fn a_version_that_cannot_start_never_takes_over() {
        for standby in ["exit 1", "sleep 30"] {
            let r = Rig::new(standby, "");
            let l = r.log(2).await;
            assert_eq!(l[0], "active 1.0.0");
            assert!(l[1].starts_with("failed 2.0.0 "), "{l:?}");
            assert_eq!(l.len(), 2);
            assert_eq!(Slots::load(r.dir.path()).unwrap().current, "1.0.0");
        }
    }

    #[tokio::test]
    async fn a_version_that_crashes_or_is_not_heard_gives_way() {
        for active in ["exit 1", "", "trap '' TERM"] {
            let r = Rig::new(READY, active);
            let l = r.log(4).await;
            assert_eq!(l[2..], ["active 2.0.0", "active 1.0.0"], "{active}");
            let s = r.slots(|s| s.trial.is_none()).await;
            assert_eq!(s.current, "1.0.0");
            assert!(s.refused.contains_key("2.0.0"));
        }
    }

    #[tokio::test]
    async fn a_server_that_is_down_is_no_reason_to_go_back() {
        let r = Rig::new(READY, "sleep 5; say heard");
        // The standby one says that the server is away.
        Rig::agent(r.dir.path(), "1.0.0", "say 'ready 1.0.0'; say silent", OLD);
        let s = r.slots(|s| s.current == "2.0.0").await;
        assert!(s.refused.is_empty());
    }

    #[tokio::test]
    async fn a_version_that_crashes_later_gives_way() {
        // Heard, and then it crashes: twice in a row is enough here.
        let r = Rig::new(READY, "say heard; sleep 1; exit 1");
        let s = r.slots(|s| s.refused.contains_key("2.0.0")).await;
        assert_eq!((s.current.as_str(), s.previous), ("1.0.0", None));
        assert_eq!(r.log(5).await.last().unwrap(), "active 1.0.0");
    }

    #[tokio::test]
    async fn a_version_installed_by_hand_is_tried_and_a_lost_slot_is_no_dead_end() {
        let d = tempfile::tempdir().unwrap();
        let at = |v: &str| {
            let p = d.path().join(format!("installed-{v}"));
            let body = format!("#!/bin/sh\necho pooltime {v}\n");
            std::fs::write(&p, body).unwrap();
            std::fs::set_permissions(&p, std::fs::Permissions::from_mode(0o755)).unwrap();
            p
        };
        let mut s = Slots {
            current: "1.70.0".into(),
            ..Default::default()
        };
        let trial = |s: &Slots, v: &str| with_command(d.path(), s.clone(), Some(&at(v))).trial;
        assert_eq!(trial(&s, "1.71.0").as_deref(), Some("1.71.0"));
        assert!(slots::slot_bin(d.path(), "1.71.0").is_file());
        assert_eq!(trial(&s, "1.70.0"), None);
        assert_eq!(trial(&s, "1.69.0"), None);
        s.refused.insert("1.71.0".into(), "it exited".into());
        assert_eq!(trial(&s, "1.71.0"), None);
        // The version to go back to is gone: the launcher ends, and starts again with what is
        // there.
        let fleet = d.path().join("fleet");
        Rig::agent(
            &fleet,
            "1.0.0",
            READY,
            "rm -rf \"$(dirname \"$0\")\"; exit 1",
        );
        slots::fill(&fleet, "0.9.0", &at("0.9.0"), &at("0.9.0")).unwrap();
        s.current = "1.0.0".into();
        s.save(&fleet).unwrap();
        let e = run(&fleet, None, Timing::default()).await.unwrap_err();
        assert!(e.to_string().contains("is gone"), "{e}");
        assert_eq!(Slots::found(&fleet).unwrap().current, "0.9.0");
    }

    #[tokio::test]
    async fn only_one_launcher_runs() {
        let r = Rig::new(READY, "say heard");
        r.log(1).await;
        let e = run(r.dir.path(), None, Timing::default())
            .await
            .unwrap_err();
        assert!(e.to_string().contains("another launcher"), "{e}");
    }
}
