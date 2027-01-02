//! The `pooltime` command line. `serve` runs the daemon; every other command is a thin client of
//! its management API ([`client`]), except `logs` (reads the log files), `disconnect` and
//! `accounts login` (both fall back to working in-process when no daemon is running).

pub mod accounts;
pub mod agent;
pub mod alone;
pub mod assistant;
pub mod checks;
pub mod client;
pub mod connect;
pub mod dialog_hook;
pub mod doctor;
pub mod fleet;
pub mod fleet_update;
pub mod keys;
pub mod logs;
pub mod models;
pub mod open;
pub mod overview;
pub mod plugin;
pub mod remote;
pub mod secrets;
pub mod server;
pub mod service;
pub mod setup;
pub mod ssh;
pub mod status;
pub mod statusline;
pub mod take_over;
pub mod transfer;
pub mod unlock;
pub mod update;
pub mod view;

use std::ffi::OsString;
use std::net::IpAddr;
use std::path::PathBuf;

use clap::{Args, Parser, Subcommand};

use crate::config::Paths;

/// Pool Claude Max and ChatGPT/Codex accounts behind one local Anthropic-compatible endpoint.
#[derive(Debug, Parser)]
#[command(name = "pooltime", version)]
pub struct Cli {
    #[command(subcommand)]
    pub command: Option<Command>,
}

/// Subcommands (more are added by later tasks).
#[derive(Debug, Subcommand)]
pub enum Command {
    /// Run the pool daemon in the foreground.
    Serve(ServeFlags),
    /// One-screen summary: accounts, 7-day headroom, alerts.
    Status {
        /// Print the raw status JSON.
        #[arg(long)]
        json: bool,
    },
    /// Manage pooled accounts.
    #[command(subcommand)]
    Accounts(accounts::AccountsCmd),
    /// Point Claude Code profiles at the pool: this machine's (the default, or --local), one on
    /// another machine (--remote URL), or none (--direct: Claude Code's own login).
    Connect {
        /// Profile ids (`default`, `claude-personal`, ...) or settings directories.
        profiles: Vec<String>,
        /// Every Claude Code profile found under ~/.claude*.
        #[arg(long, conflicts_with = "profiles")]
        all: bool,
        /// Also wrap each profile's status line to show the pool segment (restored on disconnect).
        #[arg(long, conflicts_with = "direct")]
        statusline: bool,
        /// Also register the pool's MCP server in each profile's .claude.json (removed on
        /// disconnect). This machine's pool only.
        #[arg(long, conflicts_with_all = ["remote", "direct"])]
        mcp: bool,
        /// This machine's pool (what plain `connect` does; also takes a profile back from
        /// --remote). Needs the pool running here.
        #[arg(long, conflicts_with_all = ["remote", "direct"])]
        local: bool,
        /// A pool on another machine, by its root URL (http://pool-host:3460). Checks that it
        /// answers and takes the key first. Needs no pool here.
        #[arg(long, value_name = "URL", conflicts_with = "direct")]
        remote: Option<String>,
        /// No pool: remove the pool settings so Claude Code uses its own login (`claude /login`).
        /// Works with every pool down.
        #[arg(long)]
        direct: bool,
        /// With --remote: read the remote pool's key from the first line of this file (`-`:
        /// standard input). Default: keep the key each profile already sends.
        #[arg(long, value_name = "PATH", requires = "remote")]
        auth_token_file: Option<PathBuf>,
        /// With --remote: switch even if the pool does not answer or refuses the key.
        #[arg(long, requires = "remote")]
        no_check: bool,
        /// Show what would change (and, with --remote, check the pool) without writing anything.
        #[arg(long)]
        dry_run: bool,
    },
    /// Restore Claude Code profiles' own settings (all connected ones if none are named).
    Disconnect {
        /// Profile ids or settings directories.
        profiles: Vec<String>,
    },
    /// The models the pool serves.
    #[command(subcommand)]
    Models(models::ModelsCmd),
    /// Print the dashboard URL and open it in the browser.
    Open,
    /// Print a one-time code that unlocks an already open dashboard tab (instead of a new tab).
    Unlock,
    /// Show the daemon's logs.
    Logs(logs::LogsArgs),
    /// Run the daemon as a background service (launchd on macOS, systemd on Linux).
    #[command(subcommand)]
    Service(service::ServiceCmd),
    /// First-run wizard: accounts, background service, Claude Code profiles, then doctor.
    Setup(setup::SetupArgs),
    /// Check the installation: one line per check, exit 1 on any failure.
    Doctor {
        /// Skip asking GitHub for the latest release (also `POOLTIME_NO_VERSION_CHECK=1`).
        #[arg(long)]
        no_version_check: bool,
    },
    /// Print the pool segment for Claude Code's status line (from the daemon's cache).
    Statusline {
        /// Run this profile's original status line command (Claude Code's stdin passed on) and
        /// append the segment to its output.
        #[arg(long, value_name = "PROFILE_ID")]
        wrap: Option<String>,
        /// Check the remote pools that profiles point at and update the status line's cache
        /// (started in the background by the status line itself).
        #[arg(long, hide = true, conflicts_with = "wrap")]
        probe_remote: bool,
        /// Stand in for a repo's own status line (what pooltime puts in its
        /// .claude/settings.local.json): run it and add the segment when the session's profile
        /// shows it.
        #[arg(long, conflicts_with_all = ["wrap", "probe_remote"])]
        project: bool,
    },
    /// Fleet server: run it and manage which machines and views may join.
    #[command(subcommand)]
    Server(server::ServerCmd),
    /// Fleet agent: join a server and run this machine's Claude Code sessions for it.
    #[command(subcommand)]
    Agent(agent::AgentCmd),
    /// Fleet view: every machine's Claude Code sessions in one terminal screen.
    View(view::ViewArgs),
    /// Set up an assistant for this folder's repository, or open its page: you say what you want, it
    /// runs the sessions.
    Assistant(assistant::AssistantArgs),
    /// Manage the fleet from a joined view: set up, update and rename machines, move and restart
    /// sessions, and see which permission prompts come up.
    #[command(subcommand)]
    Fleet(fleet::FleetCmd),
    /// Plugins: list, install, enable or disable them, read their logs, run one in the foreground.
    #[command(subcommand)]
    Plugin(plugin::PluginCmd),
    /// Install the latest release (Homebrew or the install script) and move the running service
    /// onto it without closing the port.
    Update(update::UpdateArgs),
    /// On the pool's machine: let `pooltime` on other machines manage this pool (a remote admin
    /// key, full admin).
    #[command(subcommand)]
    RemoteAdmin(remote::RemoteAdminCmd),
    /// Keys that let Claude Code outside the fleet (in a CI job, say) use the pool: inference only,
    /// each with a name, its own usage and an end when removed. Anthropic refuses requests of other
    /// programs.
    #[command(subcommand)]
    Keys(keys::KeysCmd),
    /// Which pool management commands act on: this machine's, or one on another machine
    /// (`pool use-remote`).
    #[command(subcommand)]
    Pool(remote::PoolCmd),
    /// Deploy keys from a Bitwarden collection: set this machine up, list key names, run a
    /// command with the keys (macOS).
    #[command(subcommand)]
    Secrets(secrets::SecretsCmd),
    /// A shell, a command, scp or rsync on another fleet machine, through the fleet server (no
    /// port opened, no Remote Login needed): `pooltime ssh <machine> [-- cmd]`, `setup` for
    /// plain `ssh <machine>`.
    Ssh(ssh::SshArgs),
    /// Wait for the checks of a pull request, branch or commit on GitHub, without using up the hourly
    /// limits of your account there. Exit code: 0 none failed (or it was merged), 1 one failed, none
    /// started or it was closed, 8 still running when the time was up.
    Checks(checks::ChecksArgs),
}

/// `pooltime serve` flags. `--port`/`--host` override `config.toml` and `POOLTIME_PORT`/`POOLTIME_HOST`.
#[derive(Debug, Clone, Default, Args)]
pub struct ServeFlags {
    /// Port to listen on.
    #[arg(long)]
    pub port: Option<u16>,
    /// IP address to bind.
    #[arg(long)]
    pub host: Option<IpAddr>,
    /// Confirm that the pool these accounts were migrated from is stopped, so they may be served.
    // The alias is what installed services and supervisors pass.
    #[arg(long, alias = "i-stopped-bro")]
    pub old_pool_stopped: bool,
    /// Run as a supervisor that owns the port and runs the daemon as worker processes, so
    /// `pooltime service restart` hands over to a new worker without closing the port (what the
    /// background service runs).
    #[arg(long)]
    pub supervise: bool,
    /// Worker mode (set by the supervisor): serve on this inherited listening socket.
    #[arg(
        long,
        hide = true,
        requires = "control_fd",
        conflicts_with = "supervise"
    )]
    pub listen_fd: Option<i32>,
    /// Worker mode (set by the supervisor): the inherited control socket.
    #[arg(long, hide = true, requires = "listen_fd")]
    pub control_fd: Option<i32>,
    /// Supervisor mode, set by a supervisor that re-executes itself in place (`pooltime
    /// update`): the state it hands over (see `supervisor::resume`).
    #[arg(long, hide = true, requires = "supervise")]
    pub resume: Option<String>,
    /// Say which supervisor hand-over formats this binary reads, then exit (a supervisor asks
    /// this before re-executing into it).
    #[arg(long, hide = true, conflicts_with_all = ["supervise", "listen_fd"])]
    pub reexec_probe: bool,
}

/// A path flag whose empty value (`--flag ""`, or a `default_missing_value = ""`) is accepted
/// and means "clear" / "the default": clap's own `PathBuf` parser rejects an empty value.
pub(crate) fn path_or_empty() -> impl clap::builder::TypedValueParser<Value = std::path::PathBuf> {
    use clap::builder::TypedValueParser;
    clap::builder::OsStringValueParser::new().map(std::path::PathBuf::from)
}

/// What a shell reports for a command that SIGPIPE ended: 128 + 13.
const CLOSED_PIPE: i32 = 141;

/// [`run`], ending quietly when what reads the output closes it first (`pooltime status | head -1`).
/// Rust ignores SIGPIPE, so `println!` panics there; the panic still unwinds, so what a command undoes
/// on its way out is undone, but it prints nothing.
pub fn run_quiet_on_closed_pipe(args: Vec<OsString>) -> anyhow::Result<i32> {
    let default = std::panic::take_hook();
    std::panic::set_hook(Box::new(move |info| {
        if !closed_pipe(info.payload()) {
            default(info);
        }
    }));
    match std::panic::catch_unwind(std::panic::AssertUnwindSafe(|| run(args))) {
        Ok(done) => done,
        Err(p) if closed_pipe(p.as_ref()) => Ok(CLOSED_PIPE),
        Err(p) => std::panic::resume_unwind(p),
    }
}

/// Whether a panic is `println!`'s for a standard output that nobody reads any more.
fn closed_pipe(payload: &(dyn std::any::Any + Send)) -> bool {
    payload
        .downcast_ref::<String>()
        .is_some_and(|m| m.starts_with("failed printing to stdout") && m.contains("Broken pipe"))
}

/// Parse `args` (including argv[0]) and run; returns the process exit code.
pub fn run(args: Vec<OsString>) -> anyhow::Result<i32> {
    let cli = match Cli::try_parse_from(args) {
        Ok(cli) => cli,
        Err(e) => {
            // The reader may be gone (`pooltime --help | head -1`): nothing to say then.
            let _ = e.print();
            return Ok(e.exit_code());
        }
    };
    let paths = Paths::resolve();
    let Some(command) = cli.command else {
        // Bare `pooltime`: a short, bounded status (never hangs on an unreachable pool).
        let rt = tokio::runtime::Builder::new_current_thread()
            .enable_all()
            .build()?;
        let code = rt.block_on(overview::run(&paths));
        rt.shutdown_timeout(std::time::Duration::from_millis(100));
        return code;
    };
    // Runs on every status line refresh: no runtime, no network.
    if let Command::Statusline {
        wrap,
        probe_remote,
        project,
    } = command
    {
        if probe_remote {
            crate::claude_code::remote::probe_remote_now(&paths)?;
            return Ok(0);
        }
        return Ok(statusline::run(&paths, wrap, project));
    }
    // Runs beside every question dialog, and says nothing on any trouble: no runtime, no setup.
    if let Command::Agent(agent::AgentCmd::DialogHook { prompts }) = command {
        return Ok(dialog_hook::run(&paths.home, prompts));
    }
    // Blocking `bw` and Keychain calls, then the command in the foreground: no runtime.
    if let Command::Secrets(cmd) = command {
        return secrets::run(&paths, cmd);
    }
    // Blocking `gh` calls, and sleep.
    if let Command::Checks(args) = command {
        return checks::run(args);
    }
    if let Command::Serve(ServeFlags {
        reexec_probe: true, ..
    }) = command
    {
        return Ok(reexec_probe(&paths));
    }
    let supervise = matches!(&command, Command::Serve(f) if f.supervise);
    if matches!(&command, Command::Serve(f) if f.listen_fd.is_some()) {
        // A worker: the supervisor's upgrade signal (`pkill -USR2`, a process-group signal)
        // must not kill it (the default action), so ignore it before anything else runs.
        // SAFETY: setting a signal disposition to SIG_IGN, before any other thread exists.
        unsafe {
            libc::signal(libc::SIGUSR2, libc::SIG_IGN);
        }
    }
    let mut builder = tokio::runtime::Builder::new_multi_thread();
    builder.enable_all();
    if supervise {
        // Only the supervisor's own (main) thread takes its signals; see `supervisor::resume`.
        builder.on_thread_start(crate::supervisor::resume::block_signals);
    }
    let rt = builder.build()?;
    rt.block_on(async move {
        match command {
            Command::Serve(flags) if flags.supervise => crate::supervisor::run(paths, flags).await,
            Command::Serve(flags) => {
                crate::server::daemon::run_daemon(paths, flags).await?;
                Ok(0)
            }
            Command::Status { json } => status::run(&client::require(&paths).await?, json).await,
            Command::Accounts(cmd) => accounts::run(&paths, cmd).await,
            Command::Connect {
                profiles,
                all,
                statusline,
                mcp,
                local,
                remote,
                direct,
                auth_token_file,
                no_check,
                dry_run,
            } => {
                let target = match (remote, direct) {
                    (Some(url), _) => connect::Target::Remote {
                        url,
                        auth_token_file,
                        no_check,
                    },
                    (None, true) => connect::Target::Direct,
                    (None, false) => connect::Target::Local,
                };
                if local || dry_run || !matches!(target, connect::Target::Local) {
                    let opts = connect::RouteOpts {
                        target,
                        all,
                        statusline,
                        mcp,
                        dry_run,
                    };
                    connect::route(&paths, profiles, opts).await
                } else {
                    connect::connect(&paths, profiles, all, statusline, mcp).await
                }
            }
            Command::Disconnect { profiles } => connect::disconnect(&paths, profiles).await,
            Command::Models(cmd) => models::run(&paths, cmd).await,
            Command::Open => open::run(&paths).await,
            Command::Unlock => unlock::run(&paths).await,
            // Blocking file reads; nothing else runs on this runtime meanwhile.
            Command::Logs(args) => logs::run(&paths, args).await,
            // Short blocking calls to launchctl/systemctl.
            Command::Service(cmd) => service::run(&paths, cmd),
            // Blocking file and Keychain reads, then the identity fetches.
            Command::Setup(args) => setup::run(&paths, args).await,
            Command::Doctor { no_version_check } => {
                doctor::run(&paths, &doctor::Options::from_env(no_version_check)).await
            }
            Command::Server(cmd) => server::run(&paths, cmd).await,
            Command::Agent(cmd) => agent::run(&paths, cmd).await,
            Command::View(args) => view::run(&paths, args).await,
            Command::Assistant(args) => assistant::run(&paths, args).await,
            Command::Fleet(cmd) => fleet::run(&paths, cmd).await,
            Command::Update(args) => update::run(&paths, args).await,
            Command::Plugin(cmd) => plugin::run(&paths, cmd).await,
            Command::RemoteAdmin(cmd) => remote::run_admin(&paths, cmd).await,
            Command::Keys(cmd) => keys::run(&paths, cmd).await,
            Command::Pool(cmd) => remote::run_pool(&paths, cmd).await,
            Command::Ssh(args) => ssh::run(&paths, args).await,
            Command::Statusline { .. } | Command::Secrets(_) | Command::Checks(_) => {
                unreachable!("handled before the runtime starts")
            }
        }
    })
}

/// `serve --reexec-probe`: a supervisor asks this before it re-executes into this binary. Fails
/// (without quoting it: it may hold the proxy key) when `config.toml` does not load, since the
/// new supervisor would then run on defaults, and when the data or log directory cannot be
/// prepared or written (the new supervisor's first steps).
fn reexec_probe(paths: &Paths) -> i32 {
    if let Err(e) = crate::logging::check_writable(paths) {
        eprintln!("the log directory cannot be written: {e:#}");
        return 1;
    }
    match crate::config::Config::load(paths).and_then(|c| c.validate().map(|()| c)) {
        Ok(_) => {
            println!("{}", crate::supervisor::resume::probe_line());
            0
        }
        Err(_) => {
            eprintln!(
                "config.toml could not be loaded or is invalid; fix it (`pooltime doctor`) and \
                 retry"
            );
            1
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;
    use clap::CommandFactory;

    /// Installed supervisors and hand-edited services pass the flag's earlier spelling.
    #[test]
    fn serve_takes_both_spellings_of_old_pool_stopped() {
        for flag in ["--old-pool-stopped", "--i-stopped-bro"] {
            let cli = Cli::try_parse_from(["pooltime", "serve", flag]).unwrap();
            assert!(
                matches!(&cli.command, Some(Command::Serve(f)) if f.old_pool_stopped),
                "{flag}"
            );
        }
    }

    #[test]
    fn cli_move_parses_target_and_force() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        let args = |cli: Cli| match cli.command {
            Some(Command::Fleet(fleet::FleetCmd::Move(a))) => a,
            _ => panic!("not fleet move"),
        };
        let a = args(parse(&["fleet", "move", "api refactor", "mini-1"]).unwrap());
        assert_eq!(a.session, "api refactor");
        assert_eq!(a.to.as_deref(), Some("mini-1"));
        assert!(!a.force && !a.abort);
        let a = args(parse(&["fleet", "move", "s1", "@remote", "--force"]).unwrap());
        assert_eq!((a.to.as_deref(), a.force), (Some("@remote"), true));
        let a = args(parse(&["fleet", "move", "--abort", "s1"]).unwrap());
        assert_eq!((a.session.as_str(), a.to, a.abort), ("s1", None, true));
        // No target: the fleet picks one; a target has no place in an abort.
        let a = args(parse(&["fleet", "move", "s1"]).unwrap());
        assert_eq!((a.session.as_str(), a.to, a.abort), ("s1", None, false));
        assert!(parse(&["fleet", "move", "--abort", "s1", "mini-1"]).is_err());
        assert!(parse(&["fleet", "move", "--abort", "--force", "s1"]).is_err());
    }

    #[test]
    fn cli_definition_is_consistent() {
        Cli::command().debug_assert();
    }

    #[test]
    fn spike_flag_is_hidden_and_replaces_the_name() {
        let mut cmd = Cli::command();
        let login = cmd
            .find_subcommand_mut("accounts")
            .unwrap()
            .find_subcommand_mut("login")
            .unwrap();
        let help = login.render_long_help().to_string();
        assert!(!help.contains("spike"), "{help}");
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        assert!(parse(&["accounts", "login", "--spike-login-hint", "a@b"]).is_ok());
        assert!(parse(&["accounts", "login"]).is_err());
        assert!(parse(&["accounts", "relogin"]).is_err());
        assert!(parse(&["accounts", "relogin", "--expiring"]).is_ok());
        assert!(parse(&["accounts", "add", "x", "--email", "a@b"]).is_ok());
    }

    #[test]
    fn empty_path_values_parse_as_documented() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        // `agent set --claude-config-dir ""` clears the setting (docs/fleet.md).
        let cli = parse(&["agent", "set", "--claude-config-dir", ""]).unwrap();
        let Some(Command::Agent(agent::AgentCmd::Set {
            claude_config_dir, ..
        })) = cli.command
        else {
            panic!("not agent set");
        };
        assert_eq!(claude_config_dir, Some(std::path::PathBuf::new()));
        let cli = parse(&["agent", "set", "--claude-config-dir", "/x/cc"]).unwrap();
        let Some(Command::Agent(agent::AgentCmd::Set {
            claude_config_dir, ..
        })) = cli.command
        else {
            panic!("not agent set");
        };
        assert_eq!(claude_config_dir, Some("/x/cc".into()));
        assert!(parse(&["agent", "set", "--ssh", "", "--probe", ""]).is_ok());
        // A bare `--from-codex-auth` means the default auth.json (docs/accounts.md).
        let cli = parse(&[
            "accounts",
            "add",
            "c",
            "--provider",
            "openai",
            "--from-codex-auth",
        ]);
        let Some(Command::Accounts(accounts::AccountsCmd::Add {
            from_codex_auth, ..
        })) = cli.unwrap().command
        else {
            panic!("not accounts add");
        };
        assert_eq!(from_codex_auth, Some(std::path::PathBuf::new()));
    }

    #[test]
    fn agent_set_peers_takes_on_or_off() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        for (word, want) in [("on", true), ("off", false)] {
            let cli = parse(&["agent", "set", "--peers", word]).unwrap();
            let Some(Command::Agent(agent::AgentCmd::Set { peers, .. })) = cli.command else {
                panic!("not agent set");
            };
            assert_eq!(peers, Some(want));
        }
        assert!(parse(&["agent", "set", "--peers", "maybe"]).is_err());
    }

    #[test]
    fn config_sync_flags_parse_on_their_own() {
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        assert!(parse(&["agent", "share", "--confirm-deletes"]).is_ok());
        assert!(parse(&["agent", "share", "--secrets-profile", "claude-personal"]).is_ok());
        assert!(parse(&["agent", "share", "--secrets-profile", ""]).is_ok());
        assert!(parse(&["agent", "share", "--confirm-deletes", "--server"]).is_err());
        assert!(parse(&[
            "agent",
            "share",
            "--adopt-memory",
            "-Users-me-git-old",
            "app"
        ])
        .is_ok());
        assert!(parse(&["agent", "share", "--adopt-memory", "only-one"]).is_err());
        assert!(parse(&["agent", "share", "--adopt-memory", "a", "b", "--server"]).is_err());
        assert!(parse(&["agent", "share", "--server", "--seed"]).is_ok());
        assert!(parse(&["server", "sync"]).is_ok());
        assert!(parse(&[
            "server",
            "sync",
            "restore",
            "claude-personal",
            "--deleted-since",
            "2026-12-18T09:00:00Z"
        ])
        .is_ok());
        assert!(parse(&["server", "sync", "restore", "claude-personal"]).is_err());
        assert!(parse(&[
            "server",
            "secret",
            "set",
            "GH_TOKEN",
            "--machines",
            "mini-1,mini-2"
        ])
        .is_ok());
        assert!(parse(&[
            "server",
            "sync",
            "restore",
            "claude-personal",
            "config/CLAUDE.md"
        ])
        .is_ok());
        assert!(parse(&[
            "server",
            "sync",
            "restore",
            "claude-personal",
            "config/CLAUDE.md",
            "--version",
            "7"
        ])
        .is_ok());
    }

    #[test]
    fn agent_service_flags_parse() {
        use agent::{AgentCmd, ServiceCmd};
        let parse = |args: &[&str]| Cli::try_parse_from([&["pooltime"], args].concat());
        let install = |args: &[&str]| match parse(args).map(|c| c.command) {
            Ok(Some(Command::Agent(AgentCmd::Service(ServiceCmd::Install {
                headless,
                name,
                print,
                yes: false,
            })))) => Ok((headless, name, print)),
            Ok(other) => panic!("{other:?}"),
            Err(e) => Err(e.to_string()),
        };
        assert_eq!(
            install(&["agent", "service", "install"]),
            Ok((false, None, false))
        );
        assert_eq!(
            install(&[
                "agent",
                "service",
                "install",
                "--headless",
                "--name",
                "sandbox",
                "--print"
            ]),
            Ok((true, Some("sandbox".into()), true))
        );
        assert!(install(&["agent", "service", "install", "--print"]).is_err());
        assert!(matches!(
            parse(&["agent", "service", "install", "--headless", "--yes"])
                .unwrap()
                .command,
            Some(Command::Agent(AgentCmd::Service(ServiceCmd::Install {
                headless: true,
                yes: true,
                ..
            })))
        ));
        assert!(parse(&[
            "agent",
            "service",
            "install",
            "--headless",
            "--yes",
            "--print"
        ])
        .is_err());
        assert!(install(&["agent", "service", "install", "--name", "a/b"]).is_err());
        assert!(matches!(
            parse(&[
                "agent",
                "service",
                "uninstall",
                "--name",
                "sandbox",
                "--print"
            ])
            .unwrap()
            .command,
            Some(Command::Agent(AgentCmd::Service(ServiceCmd::Uninstall {
                name: Some(_),
                print: true,
                yes: false
            })))
        ));
    }
}
