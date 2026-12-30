//! Running Homebrew so that a failed or stuck upgrade never costs this machine its `pooltime`.
//!
//! `brew upgrade` unlinks the old version before it installs the new one. When that step hangs
//! or dies, nothing links the old one back, and every new `pooltime` (hooks, MCP headers,
//! `pooltime ssh`) fails. So brew gets a time limit here, its whole process tree is ended at that
//! limit, and [`relink`] puts the newest version that runs back, without brew's help: brew may be
//! what is stuck.

use std::collections::HashMap;
use std::path::{Path, PathBuf};
use std::process::Stdio;
use std::time::Duration;

use anyhow::Context;

use crate::release::Probe;
use crate::version::Version;

/// How long an ended brew gets between `TERM` and `KILL`.
const TERM_GRACE: Duration = Duration::from_secs(3);

/// For `brew upgrade`: it leaves the version it replaces in the Cellar, to go back to.
pub const KEEP_OLD: &[(&str, &str)] = &[("HOMEBREW_NO_INSTALL_CLEANUP", "1")];

/// Run `brew ARGS` non-interactively (this `brew`, else the one on `PATH`) for at most `limit`.
/// At the limit, or when the caller goes away, brew and everything it started is ended.
pub async fn run(
    brew: &Path,
    args: &[&str],
    envs: &[(&str, &str)],
    limit: Duration,
) -> anyhow::Result<()> {
    let program = if brew.exists() {
        brew
    } else {
        Path::new("brew")
    };
    let what = format!("`brew {}`", args.join(" "));
    // To a file, not a pipe: a child that outlives brew would hold a pipe open.
    let err = tempfile::tempfile().context("a file for brew's errors")?;
    let mut child = tokio::process::Command::new(program)
        .args(args)
        .env("NONINTERACTIVE", "1")
        .env("HOMEBREW_NO_ENV_HINTS", "1")
        // `update` ran just before when it should: nothing else runs it again.
        .env("HOMEBREW_NO_AUTO_UPDATE", "1")
        .envs(envs.iter().copied())
        .stdin(Stdio::null())
        .stdout(Stdio::null())
        .stderr(err.try_clone().context("a file for brew's errors")?)
        .spawn()
        .with_context(|| format!("running {}", program.display()))?;
    let mut tree = Tree(child.id());
    let status = match tokio::time::timeout(limit, child.wait()).await {
        Ok(s) => {
            tree.0 = None;
            s.with_context(|| format!("waiting for {what}"))?
        }
        Err(_) => {
            let pid = tree.0.take();
            // Reaped meanwhile, so it doesn't look alive for the whole grace.
            let reap = tokio::spawn(async move { child.wait().await });
            if let Some(pid) = pid {
                tokio::task::spawn_blocking(move || end_tree(pid, TERM_GRACE))
                    .await
                    .context("ending brew")?;
            }
            let _ = tokio::time::timeout(TERM_GRACE, reap).await;
            anyhow::bail!(
                "{what} took over {} min and was ended",
                limit.as_secs() / 60
            );
        }
    };
    if !status.success() {
        anyhow::bail!("{what} failed: {}", last_line(err));
    }
    Ok(())
}

fn last_line(mut f: std::fs::File) -> String {
    use std::io::{Read, Seek};
    let mut b = Vec::new();
    let _ = f.rewind();
    let _ = f.read_to_end(&mut b);
    let text = String::from_utf8_lossy(&b);
    let line = text.lines().rev().find(|l| !l.trim().is_empty());
    line.unwrap_or("it said nothing").trim().to_owned()
}

/// Ends the tree when dropped (the caller was cancelled).
struct Tree(Option<u32>);

impl Drop for Tree {
    fn drop(&mut self) {
        if let Some(pid) = self.0.take() {
            end_tree(pid, Duration::ZERO);
        }
    }
}

/// `pid` and every process below it, by `ps`: brew's install step has a process group of its own,
/// so ending brew's group would leave it.
fn tree_of(pid: u32) -> Vec<u32> {
    let out = std::process::Command::new("ps")
        .args(["-axo", "pid=,ppid="])
        .stdin(Stdio::null())
        .output();
    let text = out.map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
    below(pid, &text.unwrap_or_default())
}

fn below(pid: u32, ps: &str) -> Vec<u32> {
    let mut children: HashMap<u32, Vec<u32>> = HashMap::new();
    for l in ps.lines() {
        let mut w = l.split_whitespace().map(str::parse::<u32>);
        if let (Some(Ok(p)), Some(Ok(parent))) = (w.next(), w.next()) {
            children.entry(parent).or_default().push(p);
        }
    }
    let mut all = vec![pid];
    let mut i = 0;
    while i < all.len() {
        for c in children.get(&all[i]).into_iter().flatten() {
            if !all.contains(c) {
                all.push(*c);
            }
        }
        i += 1;
    }
    all
}

fn signal(pid: u32, sig: libc::c_int) -> bool {
    match libc::pid_t::try_from(pid) {
        // SAFETY: a signal to one process (never 0, a group or everyone).
        Ok(p) if p > 1 => unsafe { libc::kill(p, sig) == 0 },
        _ => false,
    }
}

/// `TERM` to the tree under `pid`, collected before the first signal (an orphan no longer says
/// whose it was), then `KILL` to what is left after `grace`.
fn end_tree(pid: u32, grace: Duration) {
    let mut all = tree_of(pid);
    for p in &all {
        signal(*p, libc::SIGTERM);
    }
    let until = std::time::Instant::now() + grace;
    while std::time::Instant::now() < until && all.iter().any(|p| signal(*p, 0)) {
        std::thread::sleep(Duration::from_millis(50));
    }
    // What was started while it was ending.
    let late: Vec<u32> = all.iter().flat_map(|p| tree_of(*p)).collect();
    all.extend(late);
    for p in all {
        signal(p, libc::SIGKILL);
    }
}

/// The prefix whose `bin/pooltime` is `bin`.
pub fn prefix_of(bin: &Path) -> Option<PathBuf> {
    Some(bin.parent()?.parent()?.to_path_buf())
}

/// The pooltime versions in the Cellar, newest first.
fn kegs(prefix: &Path) -> Vec<(Version, PathBuf)> {
    let mut all: Vec<(Version, PathBuf)> = std::fs::read_dir(prefix.join("Cellar/pooltime"))
        .into_iter()
        .flatten()
        .flatten()
        .filter_map(|e| Some((Version::parse(e.file_name().to_str()?)?, e.path())))
        .collect();
    all.sort_by(|a, b| b.0.cmp(&a.0));
    all
}

/// What [`relink`] found or did.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Relinked {
    /// The command works, or is no link into the Cellar (the user's own).
    Fine,
    /// It doesn't, but a brew that may be about to link it is running.
    Busy,
    /// It didn't; this version is linked now.
    To(Version),
}

/// When `<prefix>/bin/pooltime` is gone or doesn't run, link the newest version in the Cellar
/// that does, unless `busy` says a brew at work on pooltime will.
pub fn relink(
    prefix: &Path,
    probe: Probe<'_>,
    busy: &dyn Fn() -> bool,
) -> anyhow::Result<Relinked> {
    let bin = prefix.join("bin/pooltime");
    match std::fs::read_link(&bin) {
        Ok(to) if to.components().any(|c| c.as_os_str() == "Cellar") => {}
        Ok(_) => return Ok(Relinked::Fine),
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        // A file of the user's own.
        Err(_) => return Ok(Relinked::Fine),
    }
    if probe(&bin).is_some() {
        return Ok(Relinked::Fine);
    }
    if busy() {
        return Ok(Relinked::Busy);
    }
    let found = kegs(prefix)
        .into_iter()
        .find(|(_, keg)| probe(&keg.join("bin/pooltime")).is_some());
    let Some((version, _)) = found else {
        anyhow::bail!(
            "no version of pooltime in {} runs",
            prefix.join("Cellar/pooltime").display()
        );
    };
    link_version(prefix, &version)?;
    Ok(Relinked::To(version))
}

/// Link `to` again in place of the newer `drop`, which didn't work here, and remove `drop`: brew
/// then sees an old version again, and brings the new one when it is asked to.
pub fn go_back(prefix: &Path, to: &Version, drop: &Version) -> anyhow::Result<()> {
    let keg = |v: &Version| prefix.join(format!("Cellar/pooltime/{v}"));
    anyhow::ensure!(
        keg(to).join("bin/pooltime").is_file(),
        "{to} is no longer in {}",
        prefix.join("Cellar/pooltime").display()
    );
    link_version(prefix, to)?;
    if drop != to {
        let bad = keg(drop);
        if let Err(e) = std::fs::remove_dir_all(&bad) {
            tracing::warn!("could not remove {}: {e}", bad.display());
        }
    }
    Ok(())
}

/// Link `version`, as `brew link` does.
fn link_version(prefix: &Path, version: &Version) -> anyhow::Result<()> {
    // The command, the `opt` link services use, and brew's own record.
    let keg = format!("Cellar/pooltime/{version}");
    for (at, to) in [
        ("opt/pooltime", format!("../{keg}")),
        ("var/homebrew/linked/pooltime", format!("../../../{keg}")),
        ("bin/pooltime", format!("../{keg}/bin/pooltime")),
    ] {
        link(&prefix.join(at), &to).with_context(|| format!("linking {at}"))?;
    }
    Ok(())
}

/// Links `version` back when dropped before [`Undo::done`] with the command gone: the agent is
/// being stopped in the middle of an upgrade, and what starts it again is that very link. Nothing
/// is run to check it (there may be seconds left): `version` is the one running here.
pub struct Undo<'a> {
    prefix: &'a Path,
    version: &'a Version,
    done: bool,
}

impl<'a> Undo<'a> {
    pub fn new(prefix: &'a Path, version: &'a Version) -> Undo<'a> {
        Undo {
            prefix,
            version,
            done: false,
        }
    }

    pub fn done(mut self) {
        self.done = true;
    }
}

impl Drop for Undo<'_> {
    fn drop(&mut self) {
        let keg = self
            .prefix
            .join(format!("Cellar/pooltime/{}/bin/pooltime", self.version));
        if self.done || self.prefix.join("bin/pooltime").exists() || !keg.is_file() {
            return;
        }
        match link_version(self.prefix, self.version) {
            Ok(()) => tracing::warn!("the upgrade was cut short; linked {} back", self.version),
            Err(e) => tracing::warn!("the upgrade was cut short, and the command is gone: {e:#}"),
        }
    }
}

/// [`relink`] for the command at `bin`, on this machine as it is now.
///
/// An install step of pooltime's that is stuck is ended first: whoever started it is gone or
/// waits for ever, and it holds brew's lock, so no later upgrade could run either.
pub fn relink_now(bin: &Path) -> anyhow::Result<Relinked> {
    let prefix = prefix_of(bin).context("the command has no Homebrew prefix")?;
    relink(&prefix, &crate::release::probe_version, &|| {
        let now = ps();
        for pid in stuck(&now, STUCK_AFTER) {
            tracing::warn!(pid, "ending a Homebrew install of pooltime that is stuck");
            end_tree(pid, TERM_GRACE);
        }
        working(&now)
    })
}

/// Make `at` a link to `to`, replacing what is there in one step.
fn link(at: &Path, to: &str) -> std::io::Result<()> {
    let dir = at.parent().unwrap_or(Path::new("/"));
    std::fs::create_dir_all(dir)?;
    let staged = dir.join(format!(".pooltime.link.{}", std::process::id()));
    let _ = std::fs::remove_file(&staged);
    std::os::unix::fs::symlink(to, &staged)?;
    std::fs::rename(&staged, at).inspect_err(|_| {
        let _ = std::fs::remove_file(&staged);
    })
}

/// Remove the kegs older than `keep_from`: upgrades leave the version before in place to go back
/// to (brew's own cleanup is off), so one spare is kept, not all.
pub fn prune(prefix: &Path, keep_from: &Version) {
    for (v, keg) in kegs(prefix) {
        if v < *keep_from {
            match std::fs::remove_dir_all(&keg) {
                Ok(()) => tracing::info!("removed the old {}", keg.display()),
                Err(e) => tracing::warn!("could not remove {}: {e}", keg.display()),
            }
        }
    }
}

/// A prebuilt binary installs in seconds; past this its install is stuck.
pub const STUCK_AFTER: Duration = Duration::from_secs(5 * 60);
/// How long a brew command may be about to link pooltime: one that upgrades everything takes a
/// while. Past this it is not waited for.
const BREW_AT_WORK: Duration = Duration::from_secs(30 * 60);

/// `ps` as [`working`] and [`stuck`] read it.
pub fn ps() -> String {
    std::process::Command::new("ps")
        .args(["-axww", "-o", "pid=,etime=,command="])
        .stdin(Stdio::null())
        .output()
        .map(|o| String::from_utf8_lossy(&o.stdout).into_owned())
        .unwrap_or_default()
}

/// A brew that may link pooltime when it is done is running: pooltime's install step, or a
/// command that changes what is installed and names pooltime, or nothing (everything). Stuck ones
/// don't count.
pub fn working(ps: &str) -> bool {
    ps.lines().any(|l| {
        let mut w = l.split_whitespace().skip(1);
        let Some(age) = w.next().and_then(elapsed) else {
            return false;
        };
        let words: Vec<&str> = w.collect();
        if installs_pooltime(&words) {
            return age <= STUCK_AFTER;
        }
        let mut args = words
            .iter()
            .skip_while(|w| !w.ends_with("/Library/Homebrew/brew.rb"))
            .skip(1);
        let changes = args.next().is_some_and(|c| {
            [
                "upgrade",
                "install",
                "reinstall",
                "link",
                "unlink",
                "uninstall",
            ]
            .contains(c)
        });
        let mut named = args.filter(|a| !a.starts_with('-')).peekable();
        let ours =
            named.peek().is_none() || named.any(|a| a.rsplit('/').next() == Some("pooltime"));
        changes && ours && age <= BREW_AT_WORK
    })
}

fn installs_pooltime(words: &[&str]) -> bool {
    let has = |end: &str| words.iter().any(|w| w.ends_with(end));
    has("/Library/Homebrew/build.rb") && has("/pooltime.rb")
}

/// The pids of pooltime installs that have run for longer than `over`: a prebuilt binary takes
/// seconds.
pub fn stuck(ps: &str, over: Duration) -> Vec<u32> {
    ps.lines()
        .filter_map(|l| {
            let mut w = l.split_whitespace();
            let pid = w.next()?.parse().ok()?;
            let age = elapsed(w.next()?)?;
            let words: Vec<&str> = w.collect();
            (installs_pooltime(&words) && age > over).then_some(pid)
        })
        .collect()
}

/// `ps`'s `etime`: `[[dd-]hh:]mm:ss`.
fn elapsed(s: &str) -> Option<Duration> {
    let (days, rest) = match s.split_once('-') {
        Some((d, r)) => (d.parse::<u64>().ok()?, r),
        None => (0, s),
    };
    let mut secs = 0;
    for part in rest.split(':') {
        secs = secs * 60 + part.parse::<u64>().ok()?;
    }
    Some(Duration::from_secs(days * 86_400 + secs))
}

#[cfg(test)]
mod tests {
    use super::*;
    use std::os::unix::fs::PermissionsExt;

    fn script(at: &Path, body: &str) {
        std::fs::create_dir_all(at.parent().unwrap()).unwrap();
        std::fs::write(at, format!("#!/bin/sh\n{body}\n")).unwrap();
        std::fs::set_permissions(at, std::fs::Permissions::from_mode(0o755)).unwrap();
    }

    /// A prefix with a keg per version; `probe` believes those in `runs`.
    fn prefix(versions: &[&str]) -> tempfile::TempDir {
        let d = tempfile::tempdir().unwrap();
        for v in versions {
            script(
                &d.path().join(format!("Cellar/pooltime/{v}/bin/pooltime")),
                "",
            );
        }
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        d
    }

    /// Reads the version from the path a link leads to.
    fn probe(bin: &Path) -> Option<Version> {
        let real = bin.canonicalize().ok()?;
        Version::parse(real.parent()?.parent()?.file_name()?.to_str()?)
    }

    #[test]
    fn going_back_links_the_old_version_and_drops_the_new_one() {
        let d = prefix(&["1.70.0", "1.71.0"]);
        let bin = d.path().join("bin/pooltime");
        link_version(d.path(), &v("1.71.0")).unwrap();
        go_back(d.path(), &v("1.70.0"), &v("1.71.0")).unwrap();
        assert_eq!(probe(&bin), Some(v("1.70.0")));
        assert!(!d.path().join("Cellar/pooltime/1.71.0").exists());
        // Nothing to go back to: what works stays.
        assert!(go_back(d.path(), &v("1.69.0"), &v("1.70.0")).is_err());
        assert_eq!(probe(&bin), Some(v("1.70.0")));
    }

    fn v(s: &str) -> Version {
        Version::parse(s).unwrap()
    }

    #[tokio::test]
    async fn a_stuck_child_in_its_own_group_is_ended() {
        let d = tempfile::tempdir().unwrap();
        let brew = d.path().join("brew");
        let pid = d.path().join("pid");
        // As brew's install step: a group of its own (`set -m`), and deaf to TERM.
        script(
            &brew,
            &format!(
                "set -m\nsh -c 'trap \"\" TERM; echo $$ > {}; while :; do sleep 1; done' &\nwait",
                pid.display()
            ),
        );
        let e = run(&brew, &["upgrade"], &[], Duration::from_secs(2))
            .await
            .unwrap_err()
            .to_string();
        assert!(e.contains("was ended"), "{e}");
        let child: u32 = std::fs::read_to_string(&pid)
            .unwrap()
            .trim()
            .parse()
            .unwrap();
        // An orphan's zombie may take a moment to be reaped.
        for _ in 0..100 {
            if !signal(child, 0) {
                return;
            }
            tokio::time::sleep(Duration::from_millis(50)).await;
        }
        panic!("the install step is still there");
    }

    #[tokio::test]
    async fn a_failure_says_brews_last_line() {
        let d = tempfile::tempdir().unwrap();
        let brew = d.path().join("brew");
        script(&brew, "echo first >&2; echo 'Error: no' >&2; exit 1");
        let e = run(&brew, &["upgrade", "x"], &[], Duration::from_secs(20)).await;
        assert_eq!(
            e.unwrap_err().to_string(),
            "`brew upgrade x` failed: Error: no"
        );
        script(&brew, "[ \"$K\" = v ]");
        run(&brew, &[], &[("K", "v")], Duration::from_secs(20))
            .await
            .unwrap();
    }

    #[test]
    fn a_missing_command_is_linked_to_the_newest_keg_that_runs() {
        let d = prefix(&["1.9.0", "1.68.0", "1.69.0"]);
        let p = d.path();
        let broken = |b: &Path| probe(b).filter(|v| *v != Version::parse("1.69.0").unwrap());
        assert_eq!(
            relink(p, &broken, &|| false).unwrap(),
            Relinked::To(v("1.68.0"))
        );
        assert_eq!(
            std::fs::read_link(p.join("bin/pooltime")).unwrap(),
            Path::new("../Cellar/pooltime/1.68.0/bin/pooltime")
        );
        for l in ["bin/pooltime", "opt/pooltime/bin/pooltime"] {
            assert_eq!(probe(&p.join(l)), Some(v("1.68.0")), "{l}");
        }
        assert!(p.join("var/homebrew/linked/pooltime/bin").is_dir());
        // It works: nothing to do.
        assert_eq!(relink(p, &broken, &|| false).unwrap(), Relinked::Fine);
        // A link to a version that doesn't run, or to one that is gone.
        for bad in ["1.69.0", "1.70.0"] {
            link(
                &p.join("bin/pooltime"),
                &format!("../Cellar/pooltime/{bad}/bin/pooltime"),
            )
            .unwrap();
            assert_eq!(
                relink(p, &broken, &|| false).unwrap(),
                Relinked::To(v("1.68.0"))
            );
        }
    }

    #[tokio::test]
    async fn stopping_mid_upgrade_links_the_running_version_back() {
        let d = prefix(&["1.68.0"]);
        let p = d.path();
        script(&p.join("bin/brew"), "sleep 60");
        let mine = v("1.68.0");
        let upgrade = async {
            let undo = Undo::new(p, &mine);
            let r = run(
                &p.join("bin/brew"),
                &["upgrade"],
                &[],
                Duration::from_secs(50),
            )
            .await;
            undo.done();
            r
        };
        // The agent is told to stop: its update is dropped where it is.
        assert!(tokio::time::timeout(Duration::from_millis(500), upgrade)
            .await
            .is_err());
        assert_eq!(probe(&p.join("bin/pooltime")), Some(mine.clone()));
        // Done, or a command that is there: nothing changes.
        std::fs::remove_file(p.join("bin/pooltime")).unwrap();
        Undo::new(p, &mine).done();
        assert!(!p.join("bin/pooltime").exists());
    }

    #[test]
    fn a_file_of_the_users_own_is_left_alone() {
        let d = prefix(&["1.68.0"]);
        let bin = d.path().join("bin/pooltime");
        std::fs::write(&bin, "mine").unwrap();
        assert_eq!(
            relink(d.path(), &|_| None, &|| false).unwrap(),
            Relinked::Fine
        );
        assert_eq!(std::fs::read(&bin).unwrap(), b"mine");
        std::fs::remove_file(&bin).unwrap();
        std::os::unix::fs::symlink("/elsewhere/pooltime", &bin).unwrap();
        assert_eq!(
            relink(d.path(), &|_| None, &|| false).unwrap(),
            Relinked::Fine
        );
    }

    #[test]
    fn nothing_is_linked_while_a_brew_runs_or_when_no_keg_does() {
        let d = prefix(&["1.68.0"]);
        assert_eq!(relink(d.path(), &probe, &|| true).unwrap(), Relinked::Busy);
        assert!(!d.path().join("bin/pooltime").exists());
        assert!(relink(d.path(), &|_| None, &|| false).is_err());
    }

    #[test]
    fn kegs_older_than_the_running_one_go() {
        let d = prefix(&["1.67.0", "1.68.0", "1.69.0"]);
        prune(d.path(), &v("1.68.0"));
        let left: Vec<_> = kegs(d.path()).into_iter().map(|k| k.0).collect();
        assert_eq!(left, [v("1.69.0"), v("1.68.0")]);
    }

    #[test]
    fn brews_processes_are_read_from_ps() {
        let lib = "/opt/homebrew/Library/Homebrew";
        let build = format!(
            "  71 05:01 {lib}/vendor/ruby -W1 -- {lib}/build.rb /opt/homebrew/Library/Taps/chrisjenx/homebrew-tap/Formula/pooltime.rb"
        );
        let other = format!("  72 01-00:00:09 ruby {lib}/build.rb /x/Formula/wget.rb");
        let young = build.replace("05:01", "04:59");
        let five = Duration::from_secs(300);
        assert_eq!(stuck(&format!("{build}\n{other}\n{young}"), five), [71]);
        assert!(working(&young));
        // A stuck one, and another formula's, won't link pooltime.
        assert!(!working(&build) && !working(&other));
        let brew = |age: &str, args: &str| working(&format!(" 9 {age} ruby {lib}/brew.rb {args}"));
        assert!(brew("20:00", "upgrade"));
        assert!(brew("00:01", "upgrade --quiet chrisjenx/tap/pooltime"));
        assert!(!brew("00:01", "upgrade wget"));
        assert!(!brew("31:00", "upgrade"));
        assert!(!brew("00:01", "list"));
        assert!(!working(" 9 00:01 vim brew.rb upgrade"));
        assert_eq!(elapsed("01-00:00:09"), Some(Duration::from_secs(86_409)));
    }

    #[test]
    fn the_tree_is_everything_below() {
        assert_eq!(below(5, "5 1\n6 5\n7 6\n8 1\n9 7"), [5, 6, 7, 9]);
    }
}
