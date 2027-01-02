//! The fleet agent and server as background services: a launchd user agent on macOS, a systemd
//! user unit on Linux. Each runs `pooltime agent run` / `pooltime server run ...` with this
//! `POOLTIME_HOME`, restarts when it exits, and starts at login.
//!
//! A headless machine (nobody logs in at the console after a reboot) has no launchd GUI session,
//! so a user agent never starts there. With `headless` the service is instead a launchd daemon in
//! `/Library/LaunchDaemons` that runs as this user from boot (installing it needs `sudo`), or on
//! Linux the same user unit with lingering enabled, so the user's systemd starts at boot.

use std::path::{Path, PathBuf};
use std::process::Command;
use std::time::Duration;

use anyhow::{bail, Context};

use crate::config::Paths;
use crate::fleet::launcher::{adopt, slots};
use crate::fsutil::atomic_write;
use crate::service::{stable_bin, Env};

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum Role {
    Agent,
    Server,
}

impl Role {
    fn name(self) -> &'static str {
        match self {
            Role::Agent => "fleet-agent",
            Role::Server => "fleet-server",
        }
    }
}

/// One installable service: a role, optionally suffixed so that several (e.g. a sandbox agent
/// with its own `POOLTIME_HOME`) can coexist for one user.
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct Job {
    pub role: Role,
    pub name: Option<String>,
}

impl Job {
    pub fn new(role: Role) -> Job {
        Job { role, name: None }
    }

    pub fn named(role: Role, name: Option<String>) -> Job {
        Job { role, name }
    }

    /// `dev.pooltime.fleet-agent`, or `dev.pooltime.fleet-agent.NAME`.
    pub fn label(&self) -> String {
        match &self.name {
            Some(n) => format!("dev.pooltime.{}.{n}", self.role.name()),
            None => format!("dev.pooltime.{}", self.role.name()),
        }
    }

    /// `pooltime-fleet-agent.service`, or `pooltime-fleet-agent-NAME.service`.
    pub fn unit(&self) -> String {
        match &self.name {
            Some(n) => format!("pooltime-{}-{n}.service", self.role.name()),
            None => format!("pooltime-{}.service", self.role.name()),
        }
    }
}

/// A service name suffix: letters, digits, `-` and `_` (it goes into a launchd label, a file
/// name and a systemd unit name).
pub fn parse_name(s: &str) -> Result<String, String> {
    let ok = !s.is_empty()
        && s.len() <= 40
        && s.chars()
            .all(|c| c.is_ascii_alphanumeric() || c == '-' || c == '_');
    if ok {
        Ok(s.to_owned())
    } else {
        Err("use 1-40 letters, digits, '-' or '_'".into())
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq)]
pub struct Options {
    /// Run from boot without anyone logging in (launchd daemon / systemd lingering).
    pub headless: bool,
    /// Only print the privileged steps instead of running them through `sudo`.
    pub print_only: bool,
    /// Without a terminal, run `sudo -n` anyway (works only where sudo needs no password).
    /// Without it and without a terminal, sudo is never run: installing stops and says how to
    /// finish.
    pub yes: bool,
}

/// Where the (unprivileged) service definition lives.
pub fn definition_path(job: &Job, env: &Env) -> PathBuf {
    if cfg!(target_os = "macos") {
        env.home
            .join("Library/LaunchAgents")
            .join(format!("{}.plist", job.label()))
    } else {
        env.xdg_config_home
            .clone()
            .unwrap_or_else(|| env.home.join(".config"))
            .join("systemd/user")
            .join(job.unit())
    }
}

/// Where a headless macOS service's definition lives (root-owned).
pub fn daemon_path(job: &Job) -> PathBuf {
    PathBuf::from("/Library/LaunchDaemons").join(format!("{}.plist", job.label()))
}

/// The user a launchd daemon runs as, and the home it gets (a daemon starts with no `HOME`).
#[derive(Clone, Debug, PartialEq, Eq)]
pub struct RunAs {
    pub user: String,
    pub home: PathBuf,
}

pub(crate) fn xml(s: &str) -> String {
    s.replace('&', "&amp;")
        .replace('<', "&lt;")
        .replace('>', "&gt;")
        .replace('"', "&quot;")
}

pub(crate) fn unxml(s: &str) -> String {
    s.replace("&lt;", "<")
        .replace("&gt;", ">")
        .replace("&quot;", "\"")
        .replace("&amp;", "&")
}

/// The launchd plist: a user agent, or with `run_as` a daemon running as that user.
///
/// `ProcessType` is `Interactive`: launchd runs a job without one (`Standard`) at a lower
/// priority (20 rather than 31, and the `claude` it starts inherits it), and under a busy
/// machine's builds that made a phone reply take 3 to 8 seconds instead of a fraction of one.
/// The fleet services answer someone waiting on a phone or a view.
pub fn render_plist(
    job: &Job,
    bin: &Path,
    args: &[String],
    paths: &Paths,
    run_as: Option<&RunAs>,
) -> String {
    let log = log_path(job, paths);
    let argv: String = std::iter::once(bin.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|a| format!("    <string>{}</string>\n", xml(&a)))
        .collect();
    let entry = |k: &str, v: &str| format!("    <key>{k}</key>\n    <string>{}</string>\n", xml(v));
    let (user, user_env) = match run_as {
        Some(r) => (
            format!(
                "  <key>UserName</key>\n  <string>{}</string>\n  <key>InitGroups</key>\n  <true/>\n",
                xml(&r.user)
            ),
            [
                entry("HOME", &r.home.to_string_lossy()),
                entry("USER", &r.user),
                entry("LOGNAME", &r.user),
            ]
            .concat(),
        ),
        None => (String::new(), String::new()),
    };
    format!(
        r#"<?xml version="1.0" encoding="UTF-8"?>
<!DOCTYPE plist PUBLIC "-//Apple//DTD PLIST 1.0//EN" "http://www.apple.com/DTDs/PropertyList-1.0.dtd">
<plist version="1.0">
<dict>
  <key>Label</key>
  <string>{label}</string>
{user}  <key>ProgramArguments</key>
  <array>
{argv}  </array>
  <key>EnvironmentVariables</key>
  <dict>
{home}{path}{user_env}  </dict>
  <key>RunAtLoad</key>
  <true/>
  <key>KeepAlive</key>
  <true/>
  <key>ThrottleInterval</key>
  <integer>10</integer>
  <key>ProcessType</key>
  <string>Interactive</string>
  <key>StandardOutPath</key>
  <string>{log}</string>
  <key>StandardErrorPath</key>
  <string>{log}</string>
</dict>
</plist>
"#,
        label = xml(&job.label()),
        home = entry("POOLTIME_HOME", &paths.home.to_string_lossy()),
        path = entry("PATH", &service_path()),
        log = xml(&log.to_string_lossy()),
    )
}

/// A word of a unit file, in quotes.
pub(crate) fn quote(s: &str) -> String {
    format!("\"{}\"", s.replace('\\', "\\\\").replace('"', "\\\""))
}

pub fn render_unit(job: &Job, bin: &Path, args: &[String], paths: &Paths) -> String {
    let exec: Vec<String> = std::iter::once(bin.to_string_lossy().into_owned())
        .chain(args.iter().cloned())
        .map(|a| quote(&a))
        .collect();
    let name = match &job.name {
        Some(n) => format!("{} ({n})", job.role.name()),
        None => job.role.name().to_owned(),
    };
    format!(
        "[Unit]\nDescription=pooltime {name}\nAfter=network-online.target\n\n[Service]\n\
         ExecStart={exec}\nEnvironment={home}\nEnvironment={path}\nRestart=always\nRestartSec=10\n\n\
         [Install]\nWantedBy=default.target\n",
        exec = exec.join(" "),
        home = quote(&format!("POOLTIME_HOME={}", paths.home.display())),
        path = quote(&format!("PATH={}", service_path())),
    )
}

/// `logs/fleet-agent.log` (a named job keeps the role's log: it has its own `POOLTIME_HOME`).
fn log_path(job: &Job, paths: &Paths) -> PathBuf {
    paths.logs.join(format!("{}.log", job.role.name()))
}

/// Make the services' log files private: the folder 0700, each role's log (created when
/// missing) 0600. The agent's log names who opened shells and what they ran (in short), so it is
/// the owner's alone. Called at install and when a service starts, so a log the service manager
/// created with the default mode is tightened too.
pub fn private_logs(paths: &Paths) -> std::io::Result<()> {
    use std::os::unix::fs::{OpenOptionsExt, PermissionsExt};
    crate::fsutil::create_private_dir(&paths.logs)?;
    std::fs::set_permissions(&paths.logs, std::fs::Permissions::from_mode(0o700))?;
    for role in [Role::Agent, Role::Server] {
        let log = paths.logs.join(format!("{}.log", role.name()));
        std::fs::OpenOptions::new()
            .create(true)
            .append(true)
            .mode(0o600)
            .open(&log)?;
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o600))?;
    }
    Ok(())
}

/// The `PATH` the service runs with: this shell's, so `claude`, `git` and `ssh` resolve as they
/// do for the user.
pub(crate) fn service_path() -> String {
    std::env::var("PATH").unwrap_or_else(|_| "/usr/local/bin:/usr/bin:/bin".into())
}

fn run(program: &str, args: &[&str]) -> anyhow::Result<std::process::Output> {
    Command::new(program)
        .args(args)
        .output()
        .with_context(|| format!("run {program}"))
}

/// The root steps that install a headless macOS service from its staged plist: replace whatever
/// is loaded under the label, put the plist in place (root-owned, as launchd requires), load it.
pub fn daemon_install_steps(job: &Job, staged: &Path) -> Vec<Vec<String>> {
    let dest = daemon_path(job).to_string_lossy().into_owned();
    let s = |v: &[&str]| v.iter().map(|s| s.to_string()).collect::<Vec<_>>();
    vec![
        s(&["launchctl", "bootout", &format!("system/{}", job.label())]),
        s(&[
            "install",
            "-m",
            "0644",
            "-o",
            "root",
            "-g",
            "wheel",
            &staged.to_string_lossy(),
            &dest,
        ]),
        s(&["launchctl", "bootstrap", "system", &dest]),
    ]
}

/// The root steps that stop and remove a headless macOS service.
pub fn daemon_uninstall_steps(job: &Job) -> Vec<Vec<String>> {
    let dest = daemon_path(job).to_string_lossy().into_owned();
    vec![
        vec![
            "launchctl".into(),
            "bootout".into(),
            format!("system/{}", job.label()),
        ],
        vec!["rm".into(), "-f".into(), dest],
    ]
}

/// A step as the line to paste into a shell.
pub fn sudo_line(step: &[String]) -> String {
    let quoted: Vec<String> = step
        .iter()
        .map(|w| {
            if !w.is_empty()
                && w.chars()
                    .all(|c| c.is_ascii_alphanumeric() || "-_./:=@".contains(c))
            {
                w.clone()
            } else {
                format!("'{}'", w.replace('\'', r"'\''"))
            }
        })
        .collect();
    format!("sudo {}", quoted.join(" "))
}

/// How `sudo` may run: asking for a password on this terminal, non-interactively (`sudo -n`,
/// approved with `--yes`), or not at all.
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub enum SudoMode {
    Ask,
    NonInteractive,
    Refuse,
}

/// sudo asks on a terminal; without one only `--yes` lets it run, as `sudo -n`. A script piped
/// into `sh` (`curl … | sh`) must not get root just because sudo happens to need no password.
pub fn sudo_mode(terminal: bool, yes: bool) -> SudoMode {
    match (terminal, yes) {
        (true, _) => SudoMode::Ask,
        (false, true) => SudoMode::NonInteractive,
        (false, false) => SudoMode::Refuse,
    }
}

/// Why sudo wasn't run, with the steps to run by hand.
pub fn refused_sudo(steps: &[Vec<String>]) -> anyhow::Error {
    let lines: Vec<String> = steps
        .iter()
        .map(|s| format!("  {}", sudo_line(s)))
        .collect();
    anyhow::anyhow!(
        "this needs sudo and there is no terminal to ask on, so nothing was run as root: run it \
         again on a terminal, pass --yes to let sudo run without one (only where sudo needs no \
         password), or run these as an administrator:\n{}",
        lines.join("\n")
    )
}

/// Run `steps` through `sudo` (asking for a password on a terminal), printing each first.
/// Without a terminal sudo runs only with `yes` ([`sudo_mode`]).
/// `launchctl bootout` may fail (nothing loaded yet); `launchctl bootstrap` is retried briefly
/// because it can race the teardown of the job it replaces.
fn run_sudo(steps: &[Vec<String>], yes: bool) -> anyhow::Result<()> {
    use std::io::IsTerminal;
    let interactive = match sudo_mode(std::io::stdin().is_terminal(), yes) {
        SudoMode::Ask => true,
        SudoMode::NonInteractive => false,
        SudoMode::Refuse => return Err(refused_sudo(steps)),
    };
    for step in steps {
        println!("  {}", sudo_line(step));
        let tolerate = step.get(1).is_some_and(|a| a == "bootout");
        let tries = if step.get(1).is_some_and(|a| a == "bootstrap") {
            5
        } else {
            1
        };
        let mut ok = false;
        for attempt in 0..tries {
            if attempt > 0 {
                std::thread::sleep(std::time::Duration::from_secs(1));
            }
            let mut cmd = Command::new("sudo");
            if !interactive {
                cmd.arg("-n");
            }
            let quiet = tolerate.then(std::process::Stdio::null);
            if let Some(q) = quiet {
                cmd.stderr(q);
            }
            let status = cmd.args(step).status().context("run sudo")?;
            if status.success() {
                ok = true;
                break;
            }
        }
        if !ok && !tolerate {
            bail!(
                "`{}` failed; run the steps above by hand (or rerun with --print)",
                sudo_line(step)
            );
        }
    }
    Ok(())
}

/// What `install` did.
#[derive(Debug)]
pub enum Installed {
    /// Installed and started; the definition's path.
    Started(PathBuf),
    /// Written (a headless macOS daemon only staged), but these root steps still have to run.
    NeedsRoot {
        definition: PathBuf,
        steps: Vec<Vec<String>>,
    },
}

fn current_user() -> anyhow::Result<String> {
    let out = run("id", &["-un"])?;
    let name = String::from_utf8_lossy(&out.stdout).trim().to_owned();
    if !out.status.success() || name.is_empty() {
        bail!("could not tell this user's name (`id -un`)");
    }
    Ok(name)
}

/// Install (or replace) and start the service running `args`; the agent's runs the launcher,
/// which runs the agent.
pub fn install(
    job: &Job,
    args: &[String],
    paths: &Paths,
    opts: Options,
) -> anyhow::Result<Installed> {
    let env = Env::from_process(paths)?;
    let bin = stable_bin(&env.bin);
    startable(Some(&bin), &crate::brew::relink_now).context("not installed")?;
    private_logs(paths).context("create the log directory")?;
    let launched = job.role == Role::Agent;
    let (bin, args) = match launched {
        true => (slots::launcher_bin(&paths.fleet_dir()), adopt::args(&bin)),
        false => (bin, args.to_vec()),
    };
    let args = &args[..];
    let path = definition_path(job, &env);
    // All that can fail comes before the service that runs now is stopped.
    let set_up = |keep| match launched {
        true => adopt::set_up(paths, keep).context("setting the launcher up"),
        false => Ok(()),
    };
    if cfg!(target_os = "macos") {
        let gui_target = format!("gui/{}/{}", env.uid, job.label());
        if opts.headless {
            // The log is opened by launchd before it drops to the user: create it as the user.
            let log = log_path(job, paths);
            std::fs::OpenOptions::new()
                .create(true)
                .append(true)
                .open(&log)
                .with_context(|| format!("create {}", log.display()))?;
            let run_as = RunAs {
                user: current_user()?,
                home: env.home.clone(),
            };
            let staged = paths.fleet_dir().join(format!("{}.plist", job.label()));
            if let Some(dir) = staged.parent() {
                std::fs::create_dir_all(dir)
                    .with_context(|| format!("create {}", dir.display()))?;
            }
            atomic_write(
                &staged,
                render_plist(job, &bin, args, paths, Some(&run_as)).as_bytes(),
                0o644,
            )?;
            // Its launcher may be loaded, and stay so when sudo is refused.
            set_up(true)?;
            // The login-session agent would run a second copy while someone is logged in.
            if path.exists() {
                let _ = run("launchctl", &["bootout", &gui_target]);
                std::fs::remove_file(&path)
                    .with_context(|| format!("remove {}", path.display()))?;
            }
            let steps = daemon_install_steps(job, &staged);
            if opts.print_only {
                return Ok(Installed::NeedsRoot {
                    definition: staged,
                    steps,
                });
            }
            println!("installing {} (needs sudo):", daemon_path(job).display());
            run_sudo(&steps, opts.yes)?;
            return Ok(Installed::Started(daemon_path(job)));
        }
        if daemon_path(job).exists() {
            bail!(
                "a headless service is installed ({}); run `pooltime agent service uninstall` \
                 first, or install with --headless again to replace it",
                daemon_path(job).display()
            );
        }
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        set_up(false)?;
        atomic_write(
            &path,
            render_plist(job, &bin, args, paths, None).as_bytes(),
            0o644,
        )?;
        if launched {
            // In a process of its own: in a `pooltime ssh` shell this one ends with the agent.
            let exe = crate::fsutil::current_bin()?;
            let mut args = vec!["agent", "restart", "--here"];
            if let Some(n) = &job.name {
                args.extend(["--name", n]);
            }
            let (ok, out) = detached(&exe, &args, &paths.logs.join("agent-restart.log"))?;
            anyhow::ensure!(
                ok,
                "{} (no one logged in at this Mac's console? a headless machine needs `service \
                 install --headless`)",
                out.trim()
            );
            return Ok(Installed::Started(path));
        }
        let _ = run("launchctl", &["bootout", &gui_target]);
        let domain = format!("gui/{}", env.uid);
        let out = run(
            "launchctl",
            &["bootstrap", &domain, &path.to_string_lossy()],
        )?;
        if !out.status.success() {
            bail!(
                "launchctl bootstrap failed: {} (no one logged in at this Mac's console? \
                 a headless machine needs `service install --headless`)",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
    } else {
        if let Some(dir) = path.parent() {
            std::fs::create_dir_all(dir).with_context(|| format!("create {}", dir.display()))?;
        }
        set_up(false)?;
        atomic_write(&path, render_unit(job, &bin, args, paths).as_bytes(), 0o644)?;
        if opts.headless && !opts.print_only {
            enable_linger(opts.yes)?;
        }
        run("systemctl", &["--user", "daemon-reload"])?;
        let out = run("systemctl", &["--user", "enable", "--now", &job.unit()])?;
        if !out.status.success() {
            bail!(
                "systemctl enable failed: {}",
                String::from_utf8_lossy(&out.stderr).trim()
            );
        }
        let _ = run("systemctl", &["--user", "restart", &job.unit()]);
        if opts.headless && opts.print_only {
            return Ok(Installed::NeedsRoot {
                definition: path,
                steps: vec![linger_step(&current_user()?)],
            });
        }
    }
    Ok(Installed::Started(path))
}

/// `loginctl enable-linger USER`: the user's systemd (and so this unit) starts at boot.
pub fn linger_step(user: &str) -> Vec<String> {
    vec!["loginctl".into(), "enable-linger".into(), user.into()]
}

/// Enable lingering for this user: without sudo when polkit allows it, else through sudo.
fn enable_linger(yes: bool) -> anyhow::Result<()> {
    let user = current_user()?;
    let out = run("loginctl", &["enable-linger", &user])?;
    if out.status.success() {
        return Ok(());
    }
    println!("enabling lingering for {user} (needs sudo):");
    run_sudo(&[linger_step(&user)], yes)
}

/// Stop the service and remove its definition (a headless one through `sudo`, or with
/// `print_only` returned as steps); returns whether one was installed.
pub fn uninstall(
    job: &Job,
    paths: &Paths,
    opts: Options,
) -> anyhow::Result<(bool, Vec<Vec<String>>)> {
    let env = Env::from_process(paths)?;
    let path = definition_path(job, &env);
    // Another job's launcher, or one of a service that isn't there, stays.
    let launcher = slots::launcher_bin(&paths.fleet_dir());
    let launched = [&path, &daemon_path(job)].into_iter().any(|p| {
        std::fs::read_to_string(p).is_ok_and(|d| program(&d).as_deref() == Some(&*launcher))
    });
    let mut had = false;
    let mut pending = Vec::new();
    if cfg!(target_os = "macos") {
        let _ = run(
            "launchctl",
            &["bootout", &format!("gui/{}/{}", env.uid, job.label())],
        );
        let daemon = daemon_path(job);
        if daemon.exists() {
            had = true;
            let steps = daemon_uninstall_steps(job);
            if opts.print_only {
                pending = steps;
            } else {
                println!("removing {} (needs sudo):", daemon.display());
                run_sudo(&steps, opts.yes)?;
            }
        }
        let staged = paths.fleet_dir().join(format!("{}.plist", job.label()));
        let _ = std::fs::remove_file(staged);
    } else {
        let _ = run("systemctl", &["--user", "disable", "--now", &job.unit()]);
    }
    match std::fs::remove_file(&path) {
        Ok(()) => had = true,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("remove {}", path.display())),
    }
    // A daemon whose removal is only printed still runs from there.
    // Nor while another service runs from it, or this one can't be stopped.
    if launched && pending.is_empty() && launcher_gone(&paths.fleet_dir()) {
        slots::remove(&paths.fleet_dir());
    }
    Ok((had, pending))
}

/// Whether the service of `job` is this pooltime home's: its definition says so, or, when that is gone,
/// its launcher still runs here.
pub(crate) fn runs_from(job: &Job, env: &Env) -> bool {
    match std::fs::read_to_string(definition_path(job, env)) {
        Ok(d) => program(&d).as_deref() == Some(&*slots::launcher_bin(&env.paths.fleet_dir())),
        Err(_) => {
            let lock = env.paths.fleet_dir().join("launcher.lock");
            lock.exists() && matches!(crate::fsutil::FileLock::try_acquire(&lock), Ok(None))
        }
    }
}

/// Wait until no launcher runs in `fleet`; whether none does.
fn launcher_gone(fleet: &Path) -> bool {
    let lock = fleet.join("launcher.lock");
    for _ in 0..GONE_WITHIN.as_secs() {
        match crate::fsutil::FileLock::try_acquire(&lock) {
            Ok(Some(_)) => return true,
            Ok(None) => std::thread::sleep(Duration::from_secs(1)),
            Err(_) => return false,
        }
    }
    false
}

/// How long a booted-out service may take to go (launchd kills it after its `ExitTimeOut`).
const GONE_WITHIN: Duration = Duration::from_secs(40);
/// How long `launchctl bootstrap` is tried again: it is refused while the old job is torn down,
/// and until it works nothing runs at all.
const BOOTSTRAP_WITHIN: Duration = Duration::from_secs(60);
/// How long the service may take to run again.
const BACK_WITHIN: Duration = Duration::from_secs(15);

/// `launchctl` with these arguments: whether it succeeded, and what it printed (stderr when it
/// failed).
type Launchctl<'a> = &'a mut dyn FnMut(&[&str]) -> anyhow::Result<(bool, String)>;

/// Boot the job `label` out of `domain`, wait for it to go, load `plist` and wait for it to run.
///
/// Not `kickstart -k`: launchd can hold a loaded job to the exact binary it was loaded with, and
/// once an update changed that file it refuses each start (`EX_CONFIG`, "needs LWCR update").
/// Loading the job again makes it look at the binary anew.
fn reload(
    label: &str,
    domain: &str,
    plist: &str,
    launchctl: Launchctl<'_>,
    pause: &mut dyn FnMut(Duration),
) -> anyhow::Result<()> {
    let target = format!("{domain}/{label}");
    let step = Duration::from_secs(1);
    let tries = |d: Duration| d.as_secs() / step.as_secs();
    // From here on an error must not end it: with the service booted out, going on is all that
    // brings it back. (`bootout` fails when it isn't loaded, which is fine.)
    let mut launchctl = |a: &[&str]| launchctl(a).unwrap_or_else(|e| (false, format!("{e:#}")));
    launchctl(&["bootout", &target]);
    for _ in 0..tries(GONE_WITHIN) {
        if !launchctl(&["print", &target]).0 {
            break;
        }
        pause(step);
    }
    let mut said = String::new();
    let mut loaded = false;
    for n in 0..tries(BOOTSTRAP_WITHIN) {
        if n > 0 {
            pause(step);
        }
        let (ok, out) = launchctl(&["bootstrap", domain, plist]);
        if ok {
            loaded = true;
            break;
        }
        said = out;
    }
    if !loaded {
        bail!(
            "launchd doesn't load it again ({}); try: launchctl bootstrap {domain} {plist}",
            said.trim()
        );
    }
    let mut last = String::new();
    for _ in 0..tries(BACK_WITHIN) {
        pause(step);
        last = launchctl(&["print", &target]).1;
        if launchd_running(&last) {
            return Ok(());
        }
    }
    bail!(
        "it did not come back within {} seconds{}; check its log",
        BACK_WITHIN.as_secs(),
        if launchd_refuses(&last) {
            " (launchd refuses its binary)"
        } else if launchd_cant_start(&last) {
            " (launchd can't start its program: EX_CONFIG)"
        } else {
            ""
        }
    )
}

/// The program a plist or unit starts.
fn program(definition: &str) -> Option<PathBuf> {
    let (_, after) = definition
        .split_once("<key>ProgramArguments</key>")
        .and_then(|(_, r)| r.split_once("<string>"))
        .or_else(|| definition.split_once("ExecStart=\""))?;
    let end = after.find(['<', '"'])?;
    Some(PathBuf::from(unxml(&after[..end])))
}

/// Make sure the service can start again before it is stopped. Homebrew takes the command away
/// while it upgrades: then it is linked back first (`relink`), and when it can't be, this fails.
fn startable(
    program: Option<&Path>,
    relink: &dyn Fn(&Path) -> anyhow::Result<crate::brew::Relinked>,
) -> anyhow::Result<()> {
    let Some(p) = program.filter(|p| p.is_absolute() && !p.exists()) else {
        return Ok(());
    };
    let homebrew = crate::brew::prefix_of(p).is_some_and(|x| x.join("Cellar/pooltime").is_dir());
    if homebrew && relink(p)? == crate::brew::Relinked::Busy {
        bail!("Homebrew is upgrading or installing; try again when it is done");
    }
    anyhow::ensure!(p.exists(), "{} is missing: reinstall pooltime", p.display());
    Ok(())
}

/// Restart an installed service onto whatever binary its definition names ([`reload`],
/// `systemctl --user restart`), and wait for it to run again. `Ok(false)`: none is installed. A
/// headless macOS daemon needs root to restart, so this only says how.
///
/// Not from a process that ends with the service: see [`detached`].
pub fn restart(job: &Job, paths: &Paths) -> anyhow::Result<bool> {
    let Status::Installed { kind, at, .. } = status(job, paths)? else {
        return Ok(false);
    };
    let env = Env::from_process(paths)?;
    // One that isn't text (a binary plist) can't be checked, which is no reason to refuse.
    let definition = std::fs::read_to_string(&at).unwrap_or_default();
    startable(program(&definition).as_deref(), &crate::brew::relink_now)
        .context("not restarted, so that what runs now goes on")?;
    if cfg!(target_os = "macos") {
        let label = job.label();
        if daemon_path(job).exists() {
            let plist = at.to_string_lossy().into_owned();
            let lines: Vec<String> = [
                vec!["bootout".to_owned(), format!("system/{label}")],
                vec!["bootstrap".into(), "system".into(), plist],
            ]
            .into_iter()
            .map(|mut s| {
                s.insert(0, "launchctl".into());
                sudo_line(&s)
            })
            .collect();
            bail!(
                "it is a headless launchd daemon, which only root can restart: {}",
                lines.join("; sleep 3; ")
            );
        }
        reload(
            &label,
            &format!("gui/{}", env.uid),
            &at.to_string_lossy(),
            &mut |args| {
                let o = run("launchctl", args)?;
                let text = if o.status.success() {
                    o.stdout
                } else {
                    o.stderr
                };
                Ok((
                    o.status.success(),
                    String::from_utf8_lossy(&text).into_owned(),
                ))
            },
            &mut std::thread::sleep,
        )
        .with_context(|| format!("restarting the {kind}"))?;
        return Ok(true);
    }
    run("systemctl", &["--user", "daemon-reload"])?;
    let out = run("systemctl", &["--user", "restart", &job.unit()])?;
    if !out.status.success() {
        bail!(
            "restarting the {kind} failed: {}",
            String::from_utf8_lossy(&out.stderr).trim()
        );
    }
    for _ in 0..BACK_WITHIN.as_secs() {
        std::thread::sleep(Duration::from_secs(1));
        if let Status::Installed {
            running: Some(true) | None,
            ..
        } = status(job, paths)?
        {
            return Ok(true);
        }
    }
    bail!("the {kind} did not come back within 15 seconds; check its log")
}

/// The binary the services run, for a process that has to outlive this one.
pub fn own_bin(paths: &Paths) -> anyhow::Result<PathBuf> {
    let bin = Env::from_process(paths)?.bin;
    let stable = stable_bin(&bin);
    Ok(if stable.exists() { stable } else { bin })
}

/// Run `bin ARGS` in a session of its own, writing to `log`, and wait for it. A shell opened with
/// `pooltime ssh` ends with the agent; a restart asked for in one must not end halfway, with the
/// service booted out. Returns whether it succeeded, and what it wrote.
pub fn detached(bin: &Path, args: &[&str], log: &Path) -> anyhow::Result<(bool, String)> {
    use std::os::unix::process::CommandExt;
    if let Some(dir) = log.parent() {
        crate::fsutil::create_private_dir(dir)?;
    }
    let out = std::fs::File::create(log).with_context(|| format!("create {}", log.display()))?;
    let mut cmd = Command::new(bin);
    cmd.args(args)
        .stdin(std::process::Stdio::null())
        .stdout(out.try_clone()?)
        .stderr(out);
    // SAFETY: setsid only, between fork and exec.
    unsafe {
        cmd.pre_exec(|| {
            libc::setsid();
            Ok(())
        });
    }
    let status = cmd
        .status()
        .with_context(|| format!("run {}", bin.display()))?;
    let text = std::fs::read_to_string(log).unwrap_or_default();
    Ok((status.success(), text))
}

/// Whether a service is installed, and running, as `agent doctor` reports it.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Status {
    NotInstalled,
    Installed {
        /// What kind: a headless launchd daemon, a login-session agent, a systemd user unit.
        kind: &'static str,
        /// Its definition.
        at: PathBuf,
        /// `None`: couldn't ask launchd or systemd.
        running: Option<bool>,
        /// Why it can't start, when that can be told.
        trouble: Option<Trouble>,
    },
}

/// Why an installed service can't start.
#[derive(Clone, Debug, PartialEq, Eq)]
pub enum Trouble {
    /// The program its definition names is gone.
    Missing(PathBuf),
    /// launchd holds the job to a binary an update has replaced.
    Refused,
    /// launchd says `EX_CONFIG`, not why.
    CantStart,
}

/// Whether `launchctl print` output says the job runs now.
pub fn launchd_running(print: &str) -> bool {
    print.lines().any(|l| l.trim() == "state = running")
}

/// Whether `launchctl print` output says launchd refuses the job's binary: it is stopped, and
/// "needs LWCR update".
pub fn launchd_refuses(print: &str) -> bool {
    let mut lines = print.lines().map(str::trim);
    !launchd_running(print)
        && lines.any(|l| l.starts_with("properties = ") && l.contains("needs LWCR update"))
}

/// Whether it says launchd couldn't start the job's program at all: a refused binary, or none
/// there.
pub fn launchd_cant_start(print: &str) -> bool {
    let mut lines = print.lines().map(str::trim);
    !launchd_running(print) && lines.any(|l| l == "last exit code = 78: EX_CONFIG")
}

/// Why the job can't start, given its definition and what launchd prints about it.
fn trouble(definition: Option<&str>, print: Option<&str>) -> Option<Trouble> {
    if print.is_some_and(launchd_running) {
        return None;
    }
    if let Some(p) = definition
        .and_then(program)
        .filter(|p| p.is_absolute() && !p.exists())
    {
        return Some(Trouble::Missing(p));
    }
    let print = print?;
    if launchd_refuses(print) {
        Some(Trouble::Refused)
    } else {
        launchd_cant_start(print).then_some(Trouble::CantStart)
    }
}

/// The service's [`Status`], from its definition and launchd or systemd.
pub fn status(job: &Job, paths: &Paths) -> anyhow::Result<Status> {
    let env = Env::from_process(paths)?;
    let path = definition_path(job, &env);
    if cfg!(target_os = "macos") {
        let daemon = daemon_path(job);
        let (kind, at, target) = if daemon.exists() {
            (
                "headless launchd daemon",
                daemon,
                format!("system/{}", job.label()),
            )
        } else if path.exists() {
            (
                "login-session launchd agent",
                path,
                format!("gui/{}/{}", env.uid, job.label()),
            )
        } else {
            return Ok(Status::NotInstalled);
        };
        let print = run("launchctl", &["print", &target])
            .ok()
            .map(|o| String::from_utf8_lossy(&o.stdout).into_owned());
        let definition = std::fs::read_to_string(&at).ok();
        return Ok(Status::Installed {
            kind,
            at,
            running: print.as_deref().map(launchd_running),
            trouble: trouble(definition.as_deref(), print.as_deref()),
        });
    }
    if !path.exists() {
        return Ok(Status::NotInstalled);
    }
    let running = run("systemctl", &["--user", "is-active", &job.unit()])
        .ok()
        .map(|o| String::from_utf8_lossy(&o.stdout).trim() == "active");
    Ok(Status::Installed {
        kind: "systemd user unit",
        at: path,
        running,
        trouble: None,
    })
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn sudo_runs_without_a_terminal_only_when_approved() {
        assert_eq!(sudo_mode(true, false), SudoMode::Ask);
        assert_eq!(sudo_mode(true, true), SudoMode::Ask);
        assert_eq!(sudo_mode(false, true), SudoMode::NonInteractive);
        assert_eq!(sudo_mode(false, false), SudoMode::Refuse);
        let job = Job::new(Role::Agent);
        let e = refused_sudo(&daemon_uninstall_steps(&job)).to_string();
        assert!(e.contains("no terminal"), "{e}");
        assert!(e.contains("--yes"), "{e}");
        assert!(
            e.contains("sudo rm -f /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist"),
            "{e}"
        );
    }

    /// A launchd whose job is still there for `leaving` looks, refuses `refusals` loads, and then
    /// prints `after`.
    fn fake_reload(leaving: u32, refusals: u32, after: &str) -> (anyhow::Result<()>, Vec<String>) {
        let (mut leaving, mut refusals, mut loaded) = (leaving, refusals, false);
        let mut calls = Vec::new();
        let r = reload(
            "l",
            "gui/501",
            "/p.plist",
            &mut |a| {
                calls.push(a.join(" "));
                Ok(match a[0] {
                    "print" if loaded => (true, after.to_owned()),
                    "print" => {
                        let there = leaving > 0;
                        leaving = leaving.saturating_sub(1);
                        (there, "\tstate = running\n".into())
                    }
                    "bootstrap" if refusals > 0 => {
                        refusals -= 1;
                        (false, "Bootstrap failed: 5: Input/output error".into())
                    }
                    "bootstrap" => {
                        loaded = true;
                        (true, String::new())
                    }
                    _ => (true, String::new()),
                })
            },
            &mut |_| {},
        );
        (r, calls)
    }

    #[test]
    fn a_restart_loads_the_job_again() {
        let running = "\tstate = running\n";
        let (r, calls) = fake_reload(1, 1, running);
        r.unwrap();
        assert_eq!(
            calls,
            [
                "bootout gui/501/l",
                "print gui/501/l",
                "print gui/501/l",
                "bootstrap gui/501 /p.plist",
                "bootstrap gui/501 /p.plist",
                "print gui/501/l"
            ]
        );
        // One that never seems to go is loaded all the same: nothing may stay booted out.
        assert!(fake_reload(1000, 0, running).0.is_ok());
        let e = fake_reload(0, 1000, "").0.unwrap_err().to_string();
        assert!(e.contains("launchctl bootstrap gui/501 /p.plist"), "{e}");
        let e = fake_reload(0, 0, REFUSED).0.unwrap_err().to_string();
        assert!(e.contains("launchd refuses its binary"), "{e}");
    }

    #[test]
    fn a_detached_command_says_how_it_went() {
        let d = tempfile::tempdir().unwrap();
        let log = d.path().join("logs/restart.log");
        let sh = Path::new("/bin/sh");
        let (ok, out) = detached(sh, &["-c", "echo hi; echo no >&2; exit 3"], &log).unwrap();
        assert!(!ok);
        assert_eq!(out, "hi\nno\n");
        assert!(detached(sh, &["-c", "true"], &log).unwrap().0);
    }

    /// As the laptop's agent printed it on 2026-12-25.
    const REFUSED: &str = "gui/501/l = {\n\tstate = spawn scheduled\n\truns = 137\n\tlast exit code = 78: EX_CONFIG\n\tproperties = keepalive | runatload | inferred program | needs LWCR update | managed LWCR | has LWCR\n}\n";

    #[test]
    fn a_job_launchd_refuses_is_told_from_one_that_stopped() {
        assert!(launchd_refuses(REFUSED));
        // `EX_CONFIG` alone is also what a missing program gives.
        let bare = "\tstate = spawn scheduled\n\tlast exit code = 78: EX_CONFIG\n";
        assert!(!launchd_refuses(bare) && launchd_cant_start(bare));
        assert!(!launchd_refuses(
            "\tstate = waiting\n\tlast exit code = 1\n"
        ));
        // It runs: what happened before doesn't matter.
        let runs = REFUSED.replace("spawn scheduled", "running");
        assert!(!launchd_refuses(&runs));
        let gone = "<key>ProgramArguments</key>\n<array>\n<string>/no/such&amp;/pooltime</string>";
        assert_eq!(
            trouble(Some(gone), Some(REFUSED)),
            Some(Trouble::Missing("/no/such&/pooltime".into()))
        );
        assert_eq!(trouble(Some(gone), Some(&runs)), None);
        let there = gone.replace("/no/such&amp;/pooltime", "/bin/sh");
        assert_eq!(trouble(Some(&there), Some(REFUSED)), Some(Trouble::Refused));
        assert_eq!(trouble(Some(&there), Some(bare)), Some(Trouble::CantStart));
    }

    #[test]
    fn a_service_whose_program_is_gone_is_not_stopped() {
        use crate::brew::Relinked;
        let d = tempfile::tempdir().unwrap();
        let bin = d.path().join("bin/pooltime");
        std::fs::create_dir_all(d.path().join("Cellar/pooltime")).unwrap();
        std::fs::create_dir_all(d.path().join("bin")).unwrap();
        let e = startable(Some(&bin), &|_| Ok(Relinked::Busy)).unwrap_err();
        assert!(e.to_string().contains("try again"), "{e}");
        assert!(startable(Some(&bin), &|_| anyhow::bail!("none runs")).is_err());
        startable(Some(&bin), &|b| {
            std::fs::write(b, "")?;
            Ok(Relinked::To(
                crate::version::Version::parse("1.0.0").unwrap(),
            ))
        })
        .unwrap();
        // There: nothing is asked of Homebrew. Gone, and not Homebrew's: no restart.
        startable(Some(&bin), &|_| panic!("asked")).unwrap();
        let other = d.path().join("other/bin/pooltime");
        assert!(startable(Some(&other), &|_| panic!("asked")).is_err());
        let unit = render_unit(&Job::new(Role::Agent), &bin, &["agent".into()], &paths());
        assert_eq!(program(&unit), Some(bin));
    }

    #[test]
    fn launchd_print_says_whether_it_runs() {
        assert!(launchd_running(
            "system/dev.pooltime.fleet-agent = {\n\tactive count = 1\n\tstate = running\n"
        ));
        assert!(!launchd_running(
            "gui/501/dev.pooltime.fleet-agent = {\n\tstate = not running\n"
        ));
    }

    fn paths() -> Paths {
        Paths::under(Path::new("/h/.pooltime"))
    }

    #[test]
    fn the_plist_runs_the_role_with_this_home_and_logs() {
        let args = vec![
            "server".to_string(),
            "run".into(),
            "--advertise".into(),
            "a&b".into(),
        ];
        let p = render_plist(
            &Job::new(Role::Server),
            Path::new("/bin/pooltime"),
            &args,
            &paths(),
            None,
        );
        assert!(p.contains("<string>dev.pooltime.fleet-server</string>"));
        assert!(p.contains("<string>/bin/pooltime</string>\n    <string>server</string>"));
        assert!(p.contains("<string>a&amp;b</string>"));
        assert!(p.contains("<key>POOLTIME_HOME</key>\n    <string>/h/.pooltime</string>"));
        assert!(p.contains("fleet-server.log"));
        assert!(!p.contains("UserName"), "a user agent names no user");
        assert!(p.contains("<key>ProcessType</key>\n  <string>Interactive</string>"));
        assert!(!p.contains("<key>HOME</key>"));
    }

    #[test]
    fn a_headless_plist_runs_as_the_user_with_their_home() {
        let run_as = RunAs {
            user: "me".into(),
            home: "/Users/me".into(),
        };
        let job = Job::named(Role::Agent, Some("sandbox".into()));
        let args = vec!["agent".to_string(), "run".into()];
        let p = render_plist(
            &job,
            Path::new("/bin/pooltime"),
            &args,
            &paths(),
            Some(&run_as),
        );
        assert!(p.contains("<string>dev.pooltime.fleet-agent.sandbox</string>"));
        assert!(p.contains("<key>UserName</key>\n  <string>me</string>"));
        assert!(p.contains("<key>InitGroups</key>\n  <true/>"));
        assert!(p.contains("<key>HOME</key>\n    <string>/Users/me</string>"));
        assert!(p.contains("<key>USER</key>\n    <string>me</string>"));
        assert!(p.contains("<key>LOGNAME</key>\n    <string>me</string>"));
        assert!(p.contains("<key>POOLTIME_HOME</key>\n    <string>/h/.pooltime</string>"));
        assert!(p.contains("<string>/h/.pooltime/logs/fleet-agent.log</string>"));
        assert!(p.contains("<key>KeepAlive</key>\n  <true/>"));
    }

    #[test]
    fn the_unit_restarts_and_quotes_its_arguments() {
        let args = vec!["agent".to_string(), "run".into()];
        let u = render_unit(
            &Job::new(Role::Agent),
            Path::new("/bin/pooltime"),
            &args,
            &paths(),
        );
        assert!(u.contains("ExecStart=\"/bin/pooltime\" \"agent\" \"run\""));
        assert!(u.contains("Environment=\"POOLTIME_HOME=/h/.pooltime\""));
        assert!(u.contains("Restart=always"));
        assert!(u.contains("WantedBy=default.target"));
    }

    #[test]
    fn a_name_suffixes_the_label_and_unit() {
        let plain = Job::new(Role::Agent);
        assert_eq!(plain.label(), "dev.pooltime.fleet-agent");
        assert_eq!(plain.unit(), "pooltime-fleet-agent.service");
        let named = Job::named(Role::Agent, Some("sandbox".into()));
        assert_eq!(named.label(), "dev.pooltime.fleet-agent.sandbox");
        assert_eq!(named.unit(), "pooltime-fleet-agent-sandbox.service");
        assert_eq!(
            daemon_path(&named),
            PathBuf::from("/Library/LaunchDaemons/dev.pooltime.fleet-agent.sandbox.plist")
        );
        assert!(parse_name("sandbox_2-b").is_ok());
        for bad in ["", "a b", "a.b", "a/b", "ä", &"x".repeat(41)] {
            assert!(parse_name(bad).is_err(), "{bad:?}");
        }
    }

    #[test]
    fn the_root_steps_replace_and_load_the_daemon() {
        let job = Job::new(Role::Agent);
        let steps = daemon_install_steps(&job, Path::new("/Users/me/.pooltime/fleet/x.plist"));
        let lines: Vec<String> = steps.iter().map(|s| sudo_line(s)).collect();
        assert_eq!(
            lines,
            [
                "sudo launchctl bootout system/dev.pooltime.fleet-agent",
                "sudo install -m 0644 -o root -g wheel /Users/me/.pooltime/fleet/x.plist \
                 /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist",
                "sudo launchctl bootstrap system /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist",
            ]
        );
        let lines: Vec<String> = daemon_uninstall_steps(&job)
            .iter()
            .map(|s| sudo_line(s))
            .collect();
        assert_eq!(
            lines,
            [
                "sudo launchctl bootout system/dev.pooltime.fleet-agent",
                "sudo rm -f /Library/LaunchDaemons/dev.pooltime.fleet-agent.plist",
            ]
        );
        assert_eq!(
            sudo_line(&linger_step("me")),
            "sudo loginctl enable-linger me"
        );
        assert_eq!(
            sudo_line(&["install".into(), "/a b/it's".into()]),
            r"sudo install '/a b/it'\''s'"
        );
    }

    #[test]
    fn logs_are_the_owners_alone() {
        use std::os::unix::fs::PermissionsExt;
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(&d.path().join("pt"));
        std::fs::create_dir_all(&paths.logs).unwrap();
        std::fs::set_permissions(&paths.logs, std::fs::Permissions::from_mode(0o755)).unwrap();
        let log = paths.logs.join("fleet-agent.log");
        std::fs::write(&log, "x").unwrap();
        std::fs::set_permissions(&log, std::fs::Permissions::from_mode(0o644)).unwrap();
        private_logs(&paths).unwrap();
        let mode = |p: &std::path::Path| std::fs::metadata(p).unwrap().permissions().mode() & 0o777;
        assert_eq!(mode(&paths.logs), 0o700);
        assert_eq!(mode(&log), 0o600);
        assert_eq!(std::fs::read_to_string(&log).unwrap(), "x");
        assert_eq!(mode(&paths.logs.join("fleet-server.log")), 0o600);
    }
}
