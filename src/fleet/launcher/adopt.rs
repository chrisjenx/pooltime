//! Moving an agent's service that starts `pooltime agent run` itself onto the launcher, once,
//! without anyone's help, and back when the server doesn't hear the agent then.
//!
//! The agent asks ([`watch`]), and a helper outside the service does it ([`adopt`]), since the
//! service ends on the way. A headless launchd daemon needs root, so it stays as it is until
//! someone runs `pooltime agent service install --headless`.

use std::path::{Path, PathBuf};
use std::sync::Arc;
use std::time::Duration;

use anyhow::{bail, Context};
use serde::{Deserialize, Serialize};

use super::slots::{self, Now};
use crate::cli::update::{installed_bin, this_install};
use crate::config::Paths;
use crate::fleet::agent::update::Shared;
use crate::fleet::service::{self, Job, Role, Status};

/// How long the agent has run before it asks.
const AFTER: Duration = Duration::from_secs(5 * 60);
const LOOK_EVERY: Duration = Duration::from_secs(60);
/// How long the server may take to hear the agent once the launcher runs it.
const HEARD_WITHIN: Duration = Duration::from_secs(3 * 60);

const FAILED_FILE: &str = "launcher-failed.json";

/// A move that was taken back.
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Failed {
    pub version: String,
    pub why: String,
}

impl Failed {
    pub fn load(fleet: &Path) -> Option<Failed> {
        serde_json::from_slice(&std::fs::read(fleet.join(FAILED_FILE)).ok()?).ok()
    }

    fn save(&self, fleet: &Path) {
        let r = serde_json::to_vec(self)
            .map_err(std::io::Error::from)
            .and_then(|b| crate::fsutil::atomic_write(&fleet.join(FAILED_FILE), &b, 0o600));
        if let Err(e) = r {
            tracing::warn!("could not note that the launcher failed: {e}");
        }
    }
}

/// The launcher's arguments; `command`: where pooltime is installed.
pub fn args(command: &Path) -> Vec<String> {
    let mut a: Vec<String> = ["agent", "launch", "--command"].map(Into::into).into();
    a.push(command.to_string_lossy().into_owned());
    a
}

/// The plist or unit `definition` with its program `P agent run` replaced by the launcher, all
/// else as it is. `None` when it starts something else, or isn't as pooltime writes it.
pub fn definition(definition: &str, launcher: &Path) -> Option<String> {
    let launch = |old: &[String]| -> Option<Vec<String>> {
        let [program, agent, run] = old else {
            return None;
        };
        (agent == "agent" && run == "run").then(|| {
            std::iter::once(launcher.to_string_lossy().into_owned())
                .chain(args(Path::new(program)))
                .collect()
        })
    };
    if let Some((head, rest)) = definition.split_once("<key>ProgramArguments</key>") {
        let (array, tail) = rest.split_once("</array>")?;
        let old: Vec<String> = array
            .split("<string>")
            .skip(1)
            .map(|s| Some(service::unxml(s.split_once("</string>")?.0)))
            .collect::<Option<_>>()?;
        let new: String = launch(&old)?
            .iter()
            .map(|a| format!("    <string>{}</string>\n", service::xml(a)))
            .collect();
        return Some(format!(
            "{head}<key>ProgramArguments</key>\n  <array>\n{new}  </array>{tail}"
        ));
    }
    let line = definition.lines().find(|l| l.starts_with("ExecStart="))?;
    let new: Vec<String> = launch(&unquote(line.strip_prefix("ExecStart=")?)?)?
        .iter()
        .map(|a| service::quote(a))
        .collect();
    Some(definition.replacen(line, &format!("ExecStart={}", new.join(" ")), 1))
}

/// The words of a unit's command line, each in double quotes as pooltime writes them.
fn unquote(s: &str) -> Option<Vec<String>> {
    let mut words = Vec::new();
    let mut c = s.trim().chars();
    loop {
        match c.next() {
            None => return Some(words),
            Some(' ') => continue,
            Some('"') => {}
            Some(_) => return None,
        }
        let mut w = String::new();
        loop {
            match c.next()? {
                '"' => break,
                '\\' => w.push(c.next()?),
                x => w.push(x),
            }
        }
        words.push(w);
    }
}

/// Put this binary in place as the launcher and the version it runs ([`slots::set_up`]).
pub fn set_up(paths: &Paths, keep_launcher: bool) -> anyhow::Result<()> {
    let bin = crate::fsutil::current_bin().context("locating the pooltime binary")?;
    let installed = crate::fsutil::command_bin()?;
    slots::set_up(
        &paths.fleet_dir(),
        env!("CARGO_PKG_VERSION"),
        &bin,
        &installed,
        keep_launcher,
    )
}

/// Have the launcher run the installed service of `job`, or leave it as it was. From a process
/// that doesn't end with the service.
pub fn adopt(job: &Job, paths: &Paths) -> anyhow::Result<()> {
    let fleet = paths.fleet_dir();
    let Status::Installed { at, .. } = service::status(job, paths)? else {
        bail!("no agent service is installed: pooltime agent service install");
    };
    if cfg!(target_os = "macos") && at == service::daemon_path(job) {
        bail!("a headless launchd daemon needs root: pooltime agent service install --headless");
    }
    let old = std::fs::read_to_string(&at).with_context(|| format!("read {}", at.display()))?;
    let new = definition(&old, &slots::launcher_bin(&fleet))
        .with_context(|| format!("{} is not as pooltime wrote it", at.display()))?;
    set_up(paths, false)?;
    let _ = std::fs::remove_file(fleet.join("launcher.json"));
    let load = |text: &str| -> anyhow::Result<()> {
        crate::fsutil::atomic_write(&at, text.as_bytes(), 0o644)
            .with_context(|| format!("write {}", at.display()))?;
        service::restart(job, paths)?;
        Ok(())
    };
    let r = load(&new).and_then(|()| heard(&fleet, HEARD_WITHIN));
    let Err(e) = r else {
        let _ = std::fs::remove_file(fleet.join(FAILED_FILE));
        println!("the launcher runs the agent now");
        return Ok(());
    };
    Failed {
        version: env!("CARGO_PKG_VERSION").into(),
        why: format!("{e:#}"),
    }
    .save(&fleet);
    println!("the launcher didn't work ({e:#}); putting the service back as it was");
    load(&old).context("putting the service back as it was")?;
    slots::remove(&fleet);
    bail!("the service is as it was: {e:#}")
}

/// Wait until the server has heard an agent the launcher runs.
fn heard(fleet: &Path, within: Duration) -> anyhow::Result<()> {
    let until = std::time::Instant::now() + within;
    loop {
        if Now::load(fleet).is_some_and(|n| n.heard && alive(n.pid)) {
            return Ok(());
        }
        if std::time::Instant::now() >= until {
            bail!(
                "the fleet server took no report from the agent within {} seconds",
                within.as_secs()
            );
        }
        std::thread::sleep(Duration::from_secs(1).min(within));
    }
}

pub fn alive(pid: u32) -> bool {
    // SAFETY: signal 0 only checks that the process is there.
    libc::pid_t::try_from(pid).is_ok_and(|p| p > 0 && unsafe { libc::kill(p, 0) } == 0)
}

/// The service that started this very process, when launchd or systemd did.
fn job_here() -> Option<Job> {
    let name = if cfg!(target_os = "macos") {
        // Everything the agent starts has the variable too, but another parent.
        // SAFETY: getppid cannot fail.
        if unsafe { libc::getppid() } != 1 {
            return None;
        }
        std::env::var("XPC_SERVICE_NAME").ok()?
    } else {
        if std::env::var("SYSTEMD_EXEC_PID").ok()? != std::process::id().to_string() {
            return None;
        }
        let groups = std::fs::read_to_string("/proc/self/cgroup").ok()?;
        groups.trim_end().rsplit('/').next()?.to_owned()
    };
    job_named(&name)
}

/// The agent's service of that label or unit name.
fn job_named(name: &str) -> Option<Job> {
    let suffix = name
        .strip_prefix("dev.pooltime.fleet-agent")
        .map(|r| r.trim_start_matches('.'))
        .or_else(|| {
            let r = name.strip_prefix("pooltime-fleet-agent")?;
            Some(r.strip_suffix(".service")?.trim_start_matches('-'))
        })?;
    let job = Job::named(Role::Agent, (!suffix.is_empty()).then(|| suffix.to_owned()));
    (job.label() == name || job.unit() == name).then_some(job)
}

/// Run the helper for `job`. Returns when it is done, or when it is left to itself; mostly this
/// process has ended by then.
fn help(job: &Job, paths: &Paths) -> anyhow::Result<()> {
    let bin = service::own_bin(paths)?;
    let mut args = vec!["agent", "service", "use-launcher"];
    if let Some(n) = &job.name {
        args.extend(["--name", n]);
    }
    if cfg!(target_os = "macos") {
        let log = paths.logs.join("agent-launcher.log");
        let (ok, out) = service::detached(&bin, &args, &log)?;
        anyhow::ensure!(ok, "{}", out.trim());
        return Ok(());
    }
    // systemd ends every process of the unit, whatever its session: a unit of its own.
    let env = |k: &str, v: &str| format!("--setenv={k}={v}");
    let out = std::process::Command::new("systemd-run")
        .args(["--user", "--collect", "--quiet"])
        .arg(env("POOLTIME_HOME", &paths.home.to_string_lossy()))
        .arg(env("PATH", &std::env::var("PATH").unwrap_or_default()))
        .arg(&bin)
        .args(&args)
        .stdin(std::process::Stdio::null())
        .output()
        .context("run systemd-run")?;
    anyhow::ensure!(
        out.status.success(),
        "systemd-run: {}",
        String::from_utf8_lossy(&out.stderr).trim()
    );
    std::thread::sleep(Duration::from_secs(60));
    Ok(())
}

/// In an agent its service started without the launcher: once the server has answered it and
/// nothing would be cut off (or after 6 hours of waiting for that), move the service onto the launcher. Never ends.
pub async fn watch(updates: Arc<Shared>, auto_update: bool, pooltime_home: PathBuf) {
    let paths = Paths::under(&pooltime_home);
    let fleet = paths.fleet_dir();
    let version = env!("CARGO_PKG_VERSION");
    let job = (!updates.is_launched() && auto_update)
        .then(job_here)
        .flatten()
        .filter(|j| !(cfg!(target_os = "macos") && service::daemon_path(j).exists()));
    let Some(job) = job else {
        return std::future::pending().await;
    };
    tokio::time::sleep(AFTER).await;
    let (mut since, mut said) = (None, false);
    loop {
        if Failed::load(&fleet).is_some_and(|f| f.version == version) {
            return std::future::pending().await;
        }
        // An update under way isn't cut short, nor does one start: held until this process ends.
        // First, so that no request waits for that update, and let go of before the next look.
        let lock = this_install().and_then(|(exe, method)| {
            let bin = installed_bin(&method, &exe);
            crate::release::try_lock(bin.parent().unwrap_or(Path::new("/")), &fleet)
        });
        if let Ok(Some(_lock)) = lock {
            match updates.quiet(true, &mut since).await {
                Ok(_held) => {
                    tracing::info!("moving the agent's service onto the launcher: it restarts");
                    let (j, p) = (job.clone(), paths.clone());
                    let r = tokio::task::spawn_blocking(move || help(&j, &p)).await;
                    let why = match r {
                        Ok(Ok(())) => "it did not restart this agent".to_owned(),
                        Ok(Err(e)) => format!("{e:#}"),
                        Err(e) => e.to_string(),
                    };
                    tracing::warn!("the agent's service stays without the launcher: {why}");
                    Failed {
                        version: version.into(),
                        why,
                    }
                    .save(&fleet);
                }
                Err(why) if !said => {
                    tracing::info!(
                        "the agent's service moves onto the launcher once nothing is cut off: {why}"
                    );
                    said = true;
                }
                Err(_) => {}
            }
        }
        tokio::time::sleep(LOOK_EVERY).await;
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_definition_keeps_all_but_its_program() {
        let paths = Paths::under(Path::new("/h/.pooltime"));
        let job = Job::new(Role::Agent);
        let bin = Path::new("/opt/home & brew/bin/pooltime");
        let old = ["agent".to_owned(), "run".into()];
        let launcher = Path::new("/h/.pooltime/fleet/launcher/pooltime");
        let plist = service::render_plist(&job, bin, &old, &paths, None)
            .replace("<integer>10</integer>", "<integer>11</integer>");
        assert_eq!(
            definition(&plist, launcher).unwrap(),
            service::render_plist(&job, launcher, &args(bin), &paths, None)
                .replace("<integer>10</integer>", "<integer>11</integer>")
        );
        let unit = service::render_unit(&job, bin, &old, &paths) + "# mine\n";
        assert_eq!(
            definition(&unit, launcher).unwrap(),
            service::render_unit(&job, launcher, &args(bin), &paths) + "# mine\n"
        );
        // On the launcher already, another program, or written by someone else.
        let done = definition(&unit, launcher).unwrap();
        assert_eq!(definition(&done, launcher), None);
        let server = ["server".to_owned(), "run".into()];
        let other = service::render_plist(&job, bin, &server, &paths, None);
        assert_eq!(definition(&other, launcher), None);
        assert_eq!(
            definition("[Service]\nExecStart=/bin/pooltime agent run\n", launcher),
            None
        );
        assert_eq!(definition("bplist00", launcher), None);
    }

    #[test]
    fn the_service_is_known_by_its_label_or_unit() {
        for name in [None, Some("sand-box".to_owned())] {
            let job = Job::named(Role::Agent, name);
            assert_eq!(job_named(&job.label()), Some(job.clone()));
            assert_eq!(job_named(&job.unit()), Some(job));
        }
        assert_eq!(job_named("dev.pooltime.fleet-server"), None);
        assert_eq!(job_named("dev.pooltime.fleet-agentx"), None);
        assert_eq!(job_named("0"), None);
    }

    #[test]
    fn only_a_live_launchers_word_counts() {
        let d = tempfile::tempdir().unwrap();
        let mut now = Now {
            pid: std::process::id(),
            heard: false,
            ..Default::default()
        };
        now.save(d.path()).unwrap();
        assert!(heard(d.path(), Duration::ZERO).is_err());
        now.heard = true;
        now.save(d.path()).unwrap();
        heard(d.path(), Duration::ZERO).unwrap();
        now.pid = u32::MAX;
        now.save(d.path()).unwrap();
        assert!(heard(d.path(), Duration::ZERO).is_err());
    }
}
