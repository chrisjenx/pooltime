//! `pooltime ssh`: a shell on another fleet machine through the fleet server (see
//! `docs/fleet.md`, "SSH to any fleet machine"). `--proxy` is OpenSSH's `ProxyCommand`;
//! `config` writes `~/.pooltime/ssh/config`; `setup` also includes it from `~/.ssh/config`.

use std::path::{Path, PathBuf};

use anyhow::{bail, Context, Result};
use clap::{Args, Subcommand};

use crate::config::Paths;
use crate::fleet::ssh::client::{self, Creds};
use crate::fleet::ssh::config::{self, Files, Included, RenderOpts, Rendered};

/// `pooltime ssh`.
#[derive(Debug, Args)]
#[command(args_conflicts_with_subcommands = true)]
pub struct SshArgs {
    #[command(subcommand)]
    pub cmd: Option<SshCmd>,
    /// The fleet machine to open a shell on.
    #[arg(value_name = "MACHINE")]
    pub machine: Option<String>,
    /// Be OpenSSH's ProxyCommand for MACHINE: move the connection's bytes over stdin and
    /// stdout, nothing else.
    #[arg(long, value_name = "MACHINE", conflicts_with = "machine")]
    pub proxy: Option<String>,
    /// A command to run there instead of a shell, after `--`.
    #[arg(last = true, value_name = "COMMAND")]
    pub command: Vec<String>,
}

#[derive(Debug, Subcommand)]
pub enum SshCmd {
    /// Write ~/.pooltime/ssh/config and known_hosts from the fleet server's list of machines
    /// (one Host per machine, its host key pinned).
    Config,
    /// `config`, plus an `Include` line for it at the top of ~/.ssh/config (once), so plain
    /// ssh, scp and rsync reach fleet machines; and the classifier rules for remote commands
    /// in the profiles this machine's agent serves.
    Setup {
        /// Leave the Claude Code profiles alone (no classifier rules).
        #[arg(long)]
        no_guard: bool,
    },
}

/// The user's home (`HOME`).
fn home() -> Result<PathBuf> {
    crate::config::home_dir().context("HOME is not set")
}

/// Every fleet machine taking shells (this one too), from the last generated config; none
/// before `pooltime ssh config` or `setup` has run.
pub fn known_machines(paths: &Paths) -> Vec<String> {
    let files = Files::in_home(&paths.home);
    std::fs::read_to_string(&files.config)
        .map(|t| config::fleet_machines(&t))
        .unwrap_or_default()
}

/// The fleet machines marked `local` (the owner's laptop) the last generated config lists;
/// `None` before `pooltime ssh config` or `setup` has run with a pooltime that lists them.
pub fn known_locals(paths: &Paths) -> Option<Vec<String>> {
    let files = Files::in_home(&paths.home);
    std::fs::read_to_string(&files.config)
        .ok()
        .and_then(|t| config::fleet_locals(&t))
}

/// Fetch the machines and write the files; what was written.
pub async fn refresh(paths: &Paths) -> Result<(Files, Rendered)> {
    let creds = Creds::load(&paths.fleet_dir())?;
    let hosts = creds.hosts().await?;
    let files = Files::in_home(&paths.home);
    let home = home()?;
    let taken = config::user_host_names(&home.join(".ssh"), &home, &files.config);
    let exe = std::env::current_exe().context("finding this pooltime binary")?;
    let pooltime_home = std::env::var_os("POOLTIME_HOME")
        .filter(|h| !h.is_empty())
        .map(PathBuf::from);
    let me = hosts.me.clone().or(creds.machine.clone());
    let me_local = hosts.me_location == Some(crate::fleet::proto::MachineLocation::Local);
    let rendered = config::render(
        &hosts.hosts,
        &RenderOpts {
            exe: &exe,
            pooltime_home: pooltime_home.as_deref(),
            known_hosts: &files.known_hosts,
            me: me.as_deref(),
            me_local,
            locations: hosts.locations,
            taken: &taken,
        },
    );
    config::write(&files, &rendered)?;
    Ok((files, rendered))
}

/// One line per machine: the names it answers to.
fn describe(r: &Rendered, out: &mut String) {
    if r.machines.is_empty() {
        out.push_str("no other fleet machine takes shells yet (each needs a pooltime with ssh)\n");
    }
    for (m, names) in &r.machines {
        out.push_str(&format!("  {m}: ssh {}\n", names.join(" or ssh ")));
    }
    for m in &r.clashing {
        out.push_str(&format!(
            "  note: your ~/.ssh/config has its own Host {m}; that entry is left alone, and this \
             one is {}\n",
            config::alias(m)
        ));
    }
}

pub async fn run(paths: &Paths, args: SshArgs) -> Result<i32> {
    if let Some(machine) = args.proxy {
        // OpenSSH shows our stderr; stdout carries only the connection.
        let creds = match Creds::load(&paths.fleet_dir()) {
            Ok(c) => c,
            Err(e) => {
                eprintln!("pooltime ssh: {e:#}");
                return Ok(255);
            }
        };
        let code = match client::proxy(&creds, &machine).await {
            Ok(()) => 0,
            Err(e) => {
                eprintln!("pooltime ssh: {machine}: {e:#}");
                255
            }
        };
        // A read of stdin may still be waiting in a blocking thread, which would hold the
        // runtime's shutdown until ssh closes our stdin: end here instead.
        std::process::exit(code);
    }
    match args.cmd {
        Some(SshCmd::Config) => {
            let (files, r) = refresh(paths).await?;
            let mut out = format!("wrote {}\n", files.config.display());
            describe(&r, &mut out);
            print!("{out}");
            Ok(0)
        }
        Some(SshCmd::Setup { no_guard }) => setup(paths, no_guard).await,
        None => {
            let Some(machine) = args.machine else {
                bail!("name a machine: pooltime ssh <machine> [-- command]");
            };
            open(paths, &machine, &args.command).await
        }
    }
}

/// `pooltime ssh setup`: the machine list, the `Include` and the classifier rules.
async fn setup(paths: &Paths, no_guard: bool) -> Result<i32> {
    let (files, r) = refresh(paths).await?;
    let home = home()?;
    let mut out = format!("✓ wrote {}\n", files.config.display());
    describe(&r, &mut out);
    let ssh_dir = home.join(".ssh");
    match config::add_include(&ssh_dir, &home, &files.config)? {
        Included::Already => out.push_str("✓ ~/.ssh/config includes it already\n"),
        Included::Added { backup } => {
            out.push_str("✓ ~/.ssh/config includes it now (at the top; nothing else changed)");
            if let Some(b) = backup {
                out.push_str(&format!(", the file as it was is kept in {}", b.display()));
            }
            out.push('\n');
        }
    }
    let mut code = 0;
    let machines = config::fleet_machines(&r.config);
    let locals = config::fleet_locals(&r.config);
    let names = crate::secrets::guard::Fleet {
        machines: &machines,
        locals: locals.as_deref(),
    };
    if !no_guard {
        let fleet = paths.fleet_dir();
        let agent = crate::fleet::agent::config::AgentConfig::path(&fleet);
        if agent.exists() {
            let cfg = crate::fleet::agent::config::AgentConfig::load(&fleet)?;
            let (dirs, shown) = crate::cli::secrets::split_served(
                crate::fleet::agent::guard_rules::served(&cfg, &fleet),
            );
            for dir in shown {
                out.push_str(&crate::cli::secrets::skipped_line(&dir));
                out.push('\n');
            }
            for dir in dirs {
                let line = crate::cli::secrets::guard_install(&dir, &names);
                if line.starts_with('✗') {
                    code = 1;
                }
                out.push_str(&line);
                out.push('\n');
            }
        } else {
            out.push_str(
                "  no fleet agent here: add the classifier rules to a profile with pooltime \
                 secrets guard --profile DIR\n",
            );
        }
    }
    if let Some(note) = allow_from_note(&paths.fleet_dir())? {
        out.push_str(&note);
        out.push('\n');
    }
    print!("{out}");
    Ok(code)
}

/// On a machine that is also where the fleet is watched from (a joined view: the laptop), and
/// takes shells from every fleet machine, a reminder that it can take fewer.
fn allow_from_note(fleet: &Path) -> Result<Option<String>> {
    use crate::fleet::agent::config::AgentConfig;
    use crate::fleet::view::client::ViewConfig;
    let agent = AgentConfig::path(fleet);
    if !agent.exists() || !ViewConfig::path(fleet).exists() {
        return Ok(None);
    }
    let shell = AgentConfig::load(fleet)?.shell;
    Ok((shell.enabled && shell.allow_from.is_empty()).then(|| {
        format!(
            "  note: every fleet machine may open a shell on this one; to allow only some, set \
             [shell] allow_from in {} (docs/fleet.md, SSH)",
            agent.display()
        )
    }))
}

/// `pooltime ssh <machine> [-- command]`: OpenSSH with the generated config.
async fn open(paths: &Paths, machine: &str, command: &[String]) -> Result<i32> {
    if !crate::fleet::server::auth::valid_name(machine) {
        bail!("{machine:?} is not a fleet machine name");
    }
    // Spelled as in the config: `ssh` matches a `Host` line's letters exactly.
    let (files, machine) = match refresh(paths).await {
        Ok((files, r)) => {
            let listed = r.machines.iter().map(|(m, _)| m);
            let Some(listed) = listed
                .filter(|m| m.eq_ignore_ascii_case(machine))
                .max_by_key(|m| *m == machine)
                .cloned()
            else {
                let known: Vec<&str> = r.machines.iter().map(|(m, _)| m.as_str()).collect();
                bail!(
                    "no machine {machine} that takes shells through the fleet server (there {})",
                    if known.is_empty() {
                        "are none".to_owned()
                    } else {
                        format!("are: {}", known.join(", "))
                    }
                );
            };
            (files, listed)
        }
        // The server is out of reach now: what was written last still names the machines.
        Err(e) => {
            let files = Files::in_home(&paths.home);
            let Ok(text) = std::fs::read_to_string(&files.config) else {
                return Err(e);
            };
            let Some(listed) = last_listed(&text, machine) else {
                bail!(
                    "no machine {machine} in the last machine list, and the fleet server is out \
                     of reach ({e:#})"
                );
            };
            eprintln!("pooltime ssh: using the last machine list ({e:#})");
            (files, listed)
        }
    };
    Ok(exec_ssh(&files.config, &config::alias(&machine), command))
}

/// `machine` as the generated config written last spells it, when it has a `Host` entry there.
fn last_listed(text: &str, machine: &str) -> Option<String> {
    text.lines()
        .filter_map(|l| l.trim().strip_prefix("Host "))
        .flat_map(str::split_whitespace)
        .filter_map(|h| h.strip_suffix(".pooltime"))
        .filter(|m| m.eq_ignore_ascii_case(machine))
        .max_by_key(|m| *m == machine)
        .map(str::to_owned)
}

/// Run `ssh -F <config> -- <host> [command]` in place of this process (`--`: nothing after it
/// is read as an ssh option); its exit code when it can't be run.
fn exec_ssh(config: &Path, host: &str, command: &[String]) -> i32 {
    use std::os::unix::process::CommandExt;
    let mut cmd = std::process::Command::new("ssh");
    cmd.arg("-F").arg(config).arg("--").arg(host).args(command);
    let e = cmd.exec();
    eprintln!("pooltime ssh: running ssh: {e} (is OpenSSH installed?)");
    255
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn a_laptop_that_takes_shells_from_all_is_reminded_of_allow_from() {
        use crate::fleet::agent::config::AgentConfig;
        use crate::fleet::view::client::ViewConfig;
        let d = tempfile::tempdir().unwrap();
        let fleet = d.path();
        let mut cfg = AgentConfig::new(
            "https://fleet.example:7443".into(),
            "tok".into(),
            "laptop".into(),
            fleet.join("ca.pem"),
        );
        cfg.save(fleet).unwrap();
        // An agent only (a mini): nothing to say.
        assert_eq!(allow_from_note(fleet).unwrap(), None);
        std::fs::write(ViewConfig::path(fleet), "").unwrap();
        let note = allow_from_note(fleet).unwrap().expect("a note");
        assert!(note.contains("[shell] allow_from"), "{note}");
        assert!(!note.contains('\n'), "one line: {note}");
        cfg.shell.allow_from = vec!["mini".into()];
        cfg.save(fleet).unwrap();
        assert_eq!(allow_from_note(fleet).unwrap(), None);
        cfg.shell.allow_from.clear();
        cfg.shell.enabled = false;
        cfg.save(fleet).unwrap();
        assert_eq!(allow_from_note(fleet).unwrap(), None);
    }

    #[test]
    fn the_last_machine_list_matches_names_in_any_case() {
        let text = "# pooltime fleet machines: mini\nHost mini.pooltime\n  HostName mini\n";
        assert_eq!(last_listed(text, "mini").as_deref(), Some("mini"));
        assert_eq!(last_listed(text, "Mini").as_deref(), Some("mini"));
        assert_eq!(last_listed(text, "MINI").as_deref(), Some("mini"));
        assert_eq!(last_listed(text, "studio"), None);
        // `ssh` is given the config's spelling: it matches letters exactly.
        let text = "Host Studio.pooltime\n";
        assert_eq!(last_listed(text, "studio").as_deref(), Some("Studio"));
    }
}
