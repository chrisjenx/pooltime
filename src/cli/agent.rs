//! `pooltime agent`: join a fleet server, run the agent, and edit its settings.

use std::path::PathBuf;

use anyhow::{bail, Context};
use clap::Subcommand;

use crate::config::Paths;
use crate::fleet::agent::{self, AgentConfig};
use crate::fleet::claude::resolve_config_dir;
use crate::fleet::service;

#[derive(Debug, Subcommand)]
pub enum AgentCmd {
    /// Join a fleet server with a code from `pooltime server add-machine`.
    Join { code: String },
    /// Run the agent in the foreground: report this machine and run the server's commands.
    Run,
    /// Share Claude Code's own files (settings, CLAUDE.md, skills, rules, hooks, project memory
    /// and each repo's .local files) with the other machines through a mounted shared folder.
    /// The seed's copies win the first time; joining machines keep a backup of what they had.
    Share {
        /// The mounted shared folder (the same share on every machine).
        #[arg(long, value_name = "DIR", required_unless_present = "off")]
        dir: Option<PathBuf>,
        /// This machine's files are the starting point (the machine the fleet was set up from).
        #[arg(long, conflicts_with = "join")]
        seed: bool,
        /// Take the shared files, keeping a backup of this machine's own.
        #[arg(long)]
        join: bool,
        /// Stop sharing. Links stay unless --restore is given too.
        #[arg(long, conflicts_with_all = ["dir", "seed", "join"])]
        off: bool,
        /// With --off: turn each linked folder back into a real folder holding the share's
        /// current content.
        #[arg(long, requires = "off")]
        restore: bool,
    },
    /// Change this machine's agent settings (applied the next time the agent starts).
    Set {
        /// Command that runs Claude Code here, as one quoted string split on whitespace, e.g.
        /// `--claude "env CLAUDE_CONFIG_DIR=/x claude"`.
        #[arg(long, value_name = "CMD")]
        claude: Option<String>,
        /// Claude Code config dir when it isn't `~/.claude` (set as `CLAUDE_CONFIG_DIR` for every
        /// `claude` the agent or a view runs here); `""` clears it.
        #[arg(long, value_name = "DIR", value_parser = crate::cli::path_or_empty())]
        claude_config_dir: Option<PathBuf>,
        /// `[user@]host` a view uses to attach to this machine.
        #[arg(long, value_name = "TARGET")]
        ssh: Option<String>,
        /// A repo sessions can be dispatched to (repeatable); replaces the list.
        #[arg(long = "repo", value_name = "NAME=PATH", value_parser = parse_repo)]
        repos: Vec<(String, String)>,
        /// A folder whose subfolders (git repos or not) are offered too (repeatable); replaces the list. Only
        /// `--repo` repos are cleaned up automatically.
        #[arg(long = "repo-root", value_name = "DIR")]
        repo_roots: Vec<String>,
        /// Command whose stdout is one number (lower = more room), used for placement; one quoted
        /// string split on whitespace.
        #[arg(long, value_name = "CMD")]
        probe: Option<String>,
    },
    /// Remove merged, clean, pushed worktrees idle past `[cleanup] worktree_idle_hours` and trim
    /// configured caches over their cap, once, now.
    Cleanup {
        /// Only print what would be removed and why.
        #[arg(long)]
        dry_run: bool,
    },
    /// Point a Claude Code config dir at an Anthropic-compatible endpoint (writes its settings.json
    /// `env`).
    Setup {
        #[arg(long)]
        base_url: String,
        /// File holding the auth token; the token is never printed.
        #[arg(long)]
        auth_token_file: PathBuf,
        /// Claude Code config dir (default: CLAUDE_CONFIG_DIR or ~/.claude).
        #[arg(long)]
        claude_config_dir: Option<PathBuf>,
    },
    /// Run the agent as a background service (launchd or systemd) that starts at login.
    #[command(subcommand)]
    Service(ServiceCmd),
}

#[derive(Debug, Subcommand)]
pub enum ServiceCmd {
    /// Install (or replace) the service and start it.
    Install {
        /// Run from boot without anyone logging in (a headless machine): on macOS a launchd
        /// daemon in /Library/LaunchDaemons running as you (installed through sudo); on Linux
        /// the user unit with `loginctl enable-linger`.
        #[arg(long)]
        headless: bool,
        /// Suffix for the service's name, so a second agent (with its own POOLTIME_HOME) can
        /// run beside the default one, e.g. `--name sandbox`.
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
        /// With --headless: don't run sudo; print the root steps to run instead.
        #[arg(long, requires = "headless")]
        print: bool,
    },
    /// Stop the service and remove it.
    Uninstall {
        /// The suffix it was installed with.
        #[arg(long, value_name = "NAME", value_parser = service::parse_name)]
        name: Option<String>,
        /// Don't run sudo for a headless service; print the root steps to run instead.
        #[arg(long)]
        print: bool,
    },
}

/// At join, on a terminal: share Claude files, and is this machine the seed?
fn ask_share() -> anyhow::Result<Option<(PathBuf, bool)>> {
    use std::io::{BufRead, IsTerminal, Write};
    if !std::io::stdin().is_terminal() {
        return Ok(None);
    }
    let ask = |q: &str| -> anyhow::Result<String> {
        print!("{q}");
        std::io::stdout().flush()?;
        let mut line = String::new();
        std::io::stdin().lock().read_line(&mut line)?;
        Ok(line.trim().to_owned())
    };
    let share = ask("Shared folder for Claude files (settings, skills, memory…), empty to skip: ")?;
    if share.is_empty() {
        return Ok(None);
    }
    let share = PathBuf::from(share);
    if !share.is_dir() {
        bail!("{} is not a mounted folder", share.display());
    }
    let seed = ask("Is this the first machine, whose Claude files everyone starts from? [y/N] ")?;
    Ok(Some((share, matches!(seed.as_str(), "y" | "Y" | "yes"))))
}

fn split_command(s: &str) -> Vec<String> {
    s.split_whitespace().map(str::to_owned).collect()
}

fn parse_repo(s: &str) -> Result<(String, String), String> {
    match s.split_once('=') {
        Some((n, p)) if !n.is_empty() && !p.is_empty() => Ok((n.into(), p.into())),
        _ => Err("expected NAME=PATH".into()),
    }
}

pub async fn run(paths: &Paths, cmd: AgentCmd) -> anyhow::Result<i32> {
    let dir = paths.fleet_dir();
    match cmd {
        AgentCmd::Join { code } => {
            let (mut cfg, gateway) = agent::join(&dir, &code).await?;
            println!("joined {} as machine {}", cfg.server, cfg.machine);
            if let Some(settings) = gateway {
                println!(
                    "Claude Code here now uses the pool (its own key, in {})",
                    settings.display()
                );
            }
            if let Some((share, seed)) = ask_share()? {
                cfg.share.dir = share;
                cfg.share.seed = seed;
                cfg.save(&dir)?;
                println!("sharing Claude files via {}", cfg.share.dir.display());
            }
            println!("next: pooltime agent set --repo NAME=PATH ..., then pooltime agent run");
            Ok(0)
        }
        AgentCmd::Share {
            dir: share,
            seed,
            join,
            off,
            restore,
        } => {
            let mut cfg = AgentConfig::load(&dir)?;
            if off {
                let before = cfg.share.clone();
                cfg.share.dir = PathBuf::new();
                cfg.save(&dir)?;
                println!("sharing off");
                if restore && before.enabled() {
                    // Let a running agent see the change before its links are undone.
                    std::thread::sleep(
                        agent::runner::SHARE_EVERY + std::time::Duration::from_secs(1),
                    );
                    let repos: Vec<_> = cfg
                        .all_repos()
                        .into_values()
                        .filter_map(|p| {
                            Some(agent::share::SharedRepo {
                                project: crate::fleet::claude::prs::origin_cached(&p)?,
                                path: PathBuf::from(p),
                            })
                        })
                        .collect();
                    let Some(sharer) = agent::share::Sharer::new(
                        before,
                        cfg.claude_cli().resolved_config_dir(),
                        cfg.machine.clone(),
                        &dir,
                    ) else {
                        bail!("HOME is not set; cannot restore shared Claude Code files");
                    };
                    for p in sharer.restore(&repos)? {
                        println!("restored {}", p.display());
                    }
                }
                return Ok(0);
            }
            if !seed && !join {
                bail!("say --seed (this machine's files are the starting point) or --join");
            }
            let share = share.unwrap_or_default();
            if !share.is_dir() {
                bail!("{} is not a mounted folder", share.display());
            }
            cfg.share.dir = share;
            cfg.share.seed = seed;
            cfg.save(&dir)?;
            println!(
                "sharing Claude files via {} as {} (a running agent picks this up within seconds)",
                cfg.share.dir.display(),
                if seed {
                    "the seed"
                } else {
                    "a joining machine"
                }
            );
            Ok(0)
        }
        AgentCmd::Run => {
            init_logging();
            let cfg = AgentConfig::load(&dir)?;
            let cli = cfg.claude_cli();
            agent::run(cfg, cli, shutdown_signal()).await?;
            Ok(0)
        }
        AgentCmd::Set {
            claude,
            claude_config_dir,
            ssh,
            repos,
            repo_roots,
            probe,
        } => {
            let mut cfg = AgentConfig::load(&dir)?;
            if let Some(c) = claude {
                let argv = split_command(&c);
                if argv.is_empty() {
                    anyhow::bail!("--claude must name a command");
                }
                cfg.claude = argv;
            }
            if let Some(d) = claude_config_dir {
                if d.as_os_str().is_empty() {
                    cfg.claude_config_dir = None;
                } else if d.to_string_lossy().contains(char::is_whitespace) {
                    anyhow::bail!("--claude-config-dir must not contain spaces");
                } else {
                    cfg.claude_config_dir = Some(d);
                }
            }
            if let Some(s) = ssh {
                cfg.ssh = (!s.is_empty()).then_some(s);
            }
            if !repo_roots.is_empty() {
                cfg.repo_roots = repo_roots;
            }
            if !repos.is_empty() {
                cfg.repos = repos.into_iter().collect();
            }
            if let Some(p) = probe {
                let argv = split_command(&p);
                cfg.custom_probe = (!argv.is_empty()).then_some(argv);
            }
            cfg.save(&dir)?;
            println!("saved {}", AgentConfig::path(&dir).display());
            Ok(0)
        }
        AgentCmd::Cleanup { dry_run } => {
            init_logging();
            let cfg = AgentConfig::load(&dir)?;
            let home = crate::config::home_dir().unwrap_or_default();
            let profiles = agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)?;
            // Every profile's sessions keep their worktrees.
            let clis: Vec<_> = profiles
                .all()
                .iter()
                .filter(|p| p.dir.is_dir())
                .map(|p| p.cli.clone())
                .collect();
            let pass = agent::cleanup::run_once(
                cfg.repos.clone(),
                cfg.cleanup.clone(),
                &clis,
                Default::default(),
                dry_run,
            )
            .await;
            for line in agent::cleanup::describe(&pass, dry_run) {
                println!("{line}");
            }
            if !cfg.cleanup.enabled {
                println!("(automatic cleanup is off: [cleanup] enabled = false in agent.toml)");
            }
            Ok(if pass.errors.is_empty() { 0 } else { 1 })
        }
        AgentCmd::Service(ServiceCmd::Install {
            headless,
            name,
            print,
        }) => {
            let mut cfg = AgentConfig::load(&dir)?;
            // A service does not inherit this shell's Claude Code profile: keep it in agent.toml.
            if cfg.claude_config_dir.is_none() {
                if let Some(d) = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty()) {
                    cfg.claude_config_dir = Some(PathBuf::from(d));
                    cfg.save(&dir)?;
                    println!(
                        "using Claude Code config {} (saved to agent.toml)",
                        cfg.claude_config_dir
                            .as_ref()
                            .map_or(String::new(), |d| d.display().to_string())
                    );
                }
            }
            let job = service::Job::named(service::Role::Agent, name);
            let opts = service::Options {
                headless,
                print_only: print,
            };
            match service::install(&job, &["agent".into(), "run".into()], paths, opts)? {
                service::Installed::Started(at) => {
                    println!("agent service installed and started ({})", at.display());
                }
                service::Installed::NeedsRoot { definition, steps } => {
                    println!(
                        "agent service written ({}); to finish, run as an administrator:",
                        definition.display()
                    );
                    for step in &steps {
                        println!("  {}", service::sudo_line(step));
                    }
                }
            }
            Ok(0)
        }
        AgentCmd::Service(ServiceCmd::Uninstall { name, print }) => {
            let job = service::Job::named(service::Role::Agent, name);
            let opts = service::Options {
                headless: false,
                print_only: print,
            };
            let (had, pending) = service::uninstall(&job, paths, opts)?;
            if !pending.is_empty() {
                println!("to finish removing the headless service, run as an administrator:");
                for step in &pending {
                    println!("  {}", service::sudo_line(step));
                }
                return Ok(0);
            }
            println!(
                "{}",
                if had {
                    "agent service removed"
                } else {
                    "no agent service installed"
                }
            );
            Ok(0)
        }
        AgentCmd::Setup {
            base_url,
            auth_token_file,
            claude_config_dir,
        } => {
            let token = std::fs::read_to_string(&auth_token_file)
                .with_context(|| format!("read {}", auth_token_file.display()))?;
            let token = token.trim();
            if token.is_empty() {
                bail!("{} is empty", auth_token_file.display());
            }
            let config_dir = claude_config_dir
                .unwrap_or_else(|| resolve_config_dir(None, |k| std::env::var(k).ok()));
            let changed = agent::setup_claude_env(&config_dir, &base_url, token)?;
            let verb = if changed { "updated" } else { "already set in" };
            println!("{verb} {}", config_dir.join("settings.json").display());
            Ok(0)
        }
    }
}

fn init_logging() {
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env(crate::logging::LOG_ENV)
                .unwrap_or_else(|_| "info".into()),
        )
        .with_writer(std::io::stderr)
        .try_init();
}

async fn shutdown_signal() {
    use tokio::signal::unix::{signal, SignalKind};
    let (Ok(mut term), Ok(mut int)) = (
        signal(SignalKind::terminate()),
        signal(SignalKind::interrupt()),
    ) else {
        std::future::pending::<()>().await;
        return;
    };
    tokio::select! {
        _ = term.recv() => {}
        _ = int.recv() => {}
    }
}
