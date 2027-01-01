//! `pooltime server`: run the fleet server and manage who may join it. The management commands
//! work directly on `fleet.db` and the certificate, so they need no running server.

use std::net::{IpAddr, Ipv4Addr};

use anyhow::Context;
use clap::{ArgGroup, Args, Subcommand};

use crate::config::{FleetCfg, Paths};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, Role, JOIN_TTL};
use crate::fleet::server::{check_system_url, Hosted, JoinTarget, SavedJoin, SavedTrust};
use crate::fleet::service;
use crate::fleet::tls;

const DEFAULT_PORT: u16 = crate::fleet::server::DEFAULT_PORT;

#[derive(Debug, Subcommand)]
pub enum ServerCmd {
    /// Run the fleet server in the foreground.
    Run(RunArgs),
    /// Print a join code for a machine (an agent), and the one-liner that sets the machine up
    /// with it: run that on the machine (or `pooltime fleet onboard` from an admin view).
    AddMachine {
        name: String,
        #[command(flatten)]
        target: Target,
        #[command(flatten)]
        setup: SetupArgs,
    },
    /// Show or save the URL (and trust) join codes and setup one-liners carry by default, for
    /// when machines reach this server some other way than its first advertised host (a
    /// reverse proxy with a public URL: `--trust system`).
    JoinUrl {
        /// The https URL machines and views reach the server at.
        url: Option<String>,
        /// `pinned` (this server's own certificate; default) or `system` (the proxy's public
        /// certificate).
        #[arg(long, value_enum, requires = "url")]
        trust: Option<TrustArg>,
        /// Forget the saved URL: back to the first advertised host.
        #[arg(long, conflicts_with_all = ["url", "trust"])]
        clear: bool,
    },
    /// Print a join code for a view.
    AddView {
        name: String,
        /// Also allow managing the fleet (and, inside a pool, chat and pool status).
        #[arg(long)]
        admin: bool,
        /// Also show the code as a QR code (on stderr), for the phone app to scan.
        #[arg(long)]
        qr: bool,
        #[command(flatten)]
        target: Target,
    },
    /// Let a joined view manage the fleet too (make it an admin, as `add-view --admin` would),
    /// e.g. so `pooltime fleet onboard` can make machine join codes from it. The view keeps its
    /// token; nothing to re-join.
    Promote { name: String },
    /// Revoke a machine's or view's token (and any unused join code).
    Revoke {
        name: String,
        /// Revoke only this role's token (default: every role of NAME).
        #[arg(long, value_parser = parse_role)]
        role: Option<Role>,
    },
    /// List live tokens and pending join codes.
    Tokens {
        /// Also list revoked tokens.
        #[arg(long)]
        all: bool,
    },
    /// List project weights next to what each project is seen to cost (the last week, from this
    /// server's samples) and the weights it suggests; or set one in `[fleet.weights]`. A
    /// running server uses a change at once.
    Weights {
        /// Set a project's weight: `PROJECT=heavy|medium|light|N` (repeatable). The project is a
        /// repo name or GitHub project (`owner/repo`).
        #[arg(long = "set", value_name = "PROJECT=WEIGHT", value_parser = parse_weight)]
        set: Vec<(String, crate::config::ProjectWeight)>,
        /// Clear a project's weight (back to medium) (repeatable).
        #[arg(long = "clear", value_name = "PROJECT")]
        clear: Vec<String>,
        /// Apply the suggested weight of PROJECT (repeatable).
        #[arg(long = "apply", value_name = "PROJECT")]
        apply: Vec<String>,
    },
    /// List the cleanup times set here for single machines, or change MACHINE's: how long
    /// worktrees, build output and caches stay, in place of the ones in its agent.toml. Its agent
    /// uses a change within seconds, and keeps it while this server is away.
    Cleanup {
        /// The machine's name in the fleet.
        machine: Option<String>,
        /// Set a time: `unclaimed_hours`, `worktree_idle_hours`, `build_output_hours` or
        /// `old_days`, from 1 to 8760; `build_output_hours=0` turns that rule off (several with
        /// commas, or repeat it).
        #[arg(long = "set", value_name = "KEY=N", value_delimiter = ',', value_parser = parse_time, requires = "machine")]
        set: Vec<(String, u64)>,
        /// Leave a time to the machine's agent.toml again, or `all` of them.
        #[arg(
            long = "clear",
            value_name = "KEY",
            value_delimiter = ',',
            requires = "machine"
        )]
        clear: Vec<String>,
    },
    /// Send a test push notification to every device VIEW registered (`[fleet.push]`).
    PushTest { view: String },
    /// Secrets handed to every machine's agent, which puts them in its Claude Code settings'
    /// `env` (never shared between machines): e.g. GITHUB_PERSONAL_ACCESS_TOKEN for the github
    /// MCP plugin. Values are read from stdin and never printed.
    #[command(subcommand)]
    Secret(SecretCmd),
    /// The fleet account's Bitwarden login for `pooltime secrets`: every macOS machine but a
    /// light one saves it on its own within a minute (docs/secrets.md). Never printed.
    #[command(subcommand)]
    SecretsLogin(SecretsLoginCmd),
    /// Claude Code config the machines sync through this server (`pooltime agent share
    /// --server`): each profile's files and the conflict copies kept.
    Sync {
        #[command(subcommand)]
        cmd: Option<SyncCmd>,
    },
    /// MCP servers this server signs in to once for every machine (Slack, Linear, a Home
    /// Assistant at an https URL…): it holds the only refresh token and proxies each machine's
    /// MCP traffic with its own access token. Machines point brokered names at it by
    /// themselves.
    #[command(subcommand)]
    Mcp(McpCmd),
    /// Run the server as a background service (launchd or systemd) that starts at login.
    #[command(subcommand)]
    Service(ServiceCmd),
    /// Show or set which pooltime version the machines' agents keep themselves on: `server`
    /// (this server's own version, the default), `latest` (the newest release) or a version to
    /// pin. Lists each machine's pooltime and Claude Code versions and its last update. A
    /// running server uses a change at once.
    UpdatePolicy {
        /// `server`, `latest`, or a version such as 1.20.0 (machines newer than a pin go back
        /// to it where they can).
        #[arg(long, value_name = "server|latest|X.Y.Z", value_parser = parse_policy)]
        target: Option<crate::fleet::server::update::Policy>,
    },
    /// Update this host's pooltime, installed from a release tarball, to the newest release:
    /// the download is checked against SHA256SUMS, which must carry pooltime's release
    /// signatures (Ed25519 and post-quantum ML-DSA-65), and the new binary run before it
    /// replaces the old one (kept as pooltime.previous); then the pool moves onto it without closing its port
    /// (put back if it can't) and the fleet server's service restarts. Runs only when asked, or
    /// from the timer `--timer on` installs.
    SelfUpdate {
        /// Only say whether a newer release is out.
        #[arg(long)]
        check: bool,
        /// Do not ask (required without a terminal; the timer passes it).
        #[arg(long, short = 'y')]
        yes: bool,
        /// `on`: run `self-update --yes` every 6 hours (a systemd user timer, or a launchd job
        /// on macOS); `off`: remove it.
        #[arg(long, value_name = "on|off", value_parser = parse_on_off, conflicts_with_all = ["check", "yes"])]
        timer: Option<bool>,
        /// With the newest release installed already, still move the pool and restart the
        /// fleet server onto it (they may run an older one; `pooltime fleet update` asks for this).
        #[arg(long)]
        restart_stale: bool,
    },
}

fn parse_policy(s: &str) -> Result<crate::fleet::server::update::Policy, String> {
    crate::fleet::server::update::Policy::parse(s)
}

fn parse_on_off(s: &str) -> Result<bool, String> {
    match s {
        "on" => Ok(true),
        "off" => Ok(false),
        _ => Err("expected on or off".into()),
    }
}

/// The profile id brokered servers belong to by default: the fleet's profile.
pub const DEFAULT_MCP_PROFILE: &str = "claude-personal";

#[derive(Debug, Subcommand)]
pub enum McpCmd {
    /// Start a sign-in to the MCP server at URL as NAME (the name Claude Code shows): prints a
    /// link to open on any device (a phone works). The browser comes back to this server's
    /// public URL (`pooltime server join-url`), so it must be reachable from that device.
    Login {
        name: String,
        /// The MCP server's streamable-HTTP URL, e.g. https://mcp.linear.app/mcp.
        #[arg(long)]
        url: String,
        /// The Claude Code profile id the server is brokered for.
        #[arg(long, default_value = DEFAULT_MCP_PROFILE)]
        profile: String,
        /// A client id registered with the server (with `callback-url` as its redirect URL,
        /// or with --callback-port a localhost one), for servers without dynamic client
        /// registration. For Slack, the client id of Claude Code's Slack plugin, with
        /// --callback-port (or run `pooltime agent mcp login slack` on a machine with the plugin,
        /// which finds both).
        #[arg(long)]
        client_id: Option<String>,
        /// Also read a client secret for --client-id from stdin (a terminal gets a hidden
        /// prompt). Never taken as an argument.
        #[arg(long, requires = "client_id")]
        client_secret: bool,
        /// OAuth scopes to ask for (space-separated); default: what the server advertises.
        #[arg(long)]
        scope: Option<String>,
        /// Bind the sign-in to one repo, for a server its tracked `.mcp.json` defines: machines
        /// write it into that repo's local scope only (which outranks the project's entry of
        /// the same name), never into every repo. The repo's git remote
        /// (`github.com/OWNER/REPO`) or its config sync key (`git__github.com__owner__repo`).
        /// The same NAME can be signed in once per repo.
        #[arg(long, value_name = "REPO")]
        repo: Option<String>,
        /// Sign in like a Claude Code plugin whose client is registered with a localhost
        /// redirect (its `.mcp.json` `oauth.callbackPort`): the browser comes back to
        /// `http://localhost:PORT/callback` on the device it runs on, where nothing listens;
        /// run `pbpaste | pooltime server mcp finish` with the address it ended on copied.
        #[arg(long, value_name = "PORT")]
        callback_port: Option<u16>,
    },
    /// Finish a sign-in started with --callback-port: reads the whole address the browser
    /// ended on (`http://localhost:PORT/callback?code=…&state=…`) from stdin
    /// (`pbpaste | pooltime server mcp finish`), or asks for it at a terminal, hidden. Never
    /// an argument: it holds a sign-in code, which a shell keeps in its history.
    Finish,
    /// List brokered servers: status, when the access token expires and when it was refreshed.
    List,
    /// Forget NAME's sign-in; machines take the broker's entry out within a minute.
    Logout {
        name: String,
        #[arg(long, default_value = DEFAULT_MCP_PROFILE)]
        profile: String,
        /// The repo the sign-in is bound to (as given to `login --repo`).
        #[arg(long, value_name = "REPO")]
        repo: Option<String>,
    },
    /// Print the redirect URL to register with a server that needs a client id.
    CallbackUrl,
    /// Let MACHINE hand the broker MCP sign-ins its own Claude Code made, for names the broker
    /// doesn't have yet (`pooltime agent mcp adopt` there): a transfer, after which that
    /// machine uses the broker too. Any machine may already hand over a sign-in for a name
    /// brokered at the same URL whose sign-in the broker lost; pointing a name at another URL,
    /// or at a private address, stays `login`'s.
    AllowAdopt {
        machine: String,
        /// The profile id whose names it may add.
        #[arg(long, default_value = DEFAULT_MCP_PROFILE)]
        profile: String,
        /// Take the permission away again.
        #[arg(long)]
        off: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SecretCmd {
    /// Set NAME (an environment variable name) to the value read from stdin (a terminal gets a
    /// hidden prompt). Never takes the value as an argument.
    Set {
        name: String,
        /// Hand it only to these machines (comma-separated names); every machine by default.
        #[arg(long, value_name = "NAMES", value_delimiter = ',')]
        machines: Vec<String>,
    },
    /// List the secrets' names, when each was set and where it came from (never values).
    List,
    /// Remove NAME; agents take it out of their settings within a minute.
    Rm { name: String },
    /// Let MACHINE publish its own command-line sign-ins (gh, and the tools its agent.toml
    /// names) as secrets for every machine (`pooltime agent credentials adopt` there), hand
    /// its own MCP sign-ins of the profiles it serves (never the work profile) to the broker
    /// (`pooltime agent mcp adopt` there), and share its Bitwarden login (`pooltime secrets
    /// share` there): the machine you sign in on.
    AllowAdopt {
        machine: String,
        /// Take the permission back (what it published stays; `secret rm` removes it).
        #[arg(long)]
        off: bool,
    },
}

#[derive(Debug, Subcommand)]
pub enum SecretsLoginCmd {
    /// Set the login: client_id, client_secret and master password, from hidden prompts on a
    /// terminal or three lines on stdin (--stdin). Never taken as arguments.
    Set {
        /// Read client_id, client_secret and the master password from stdin, one per line.
        #[arg(long)]
        stdin: bool,
    },
    /// Whether the server holds a login, when it was set and by whom (never a value).
    Status,
    /// Remove the login; each machine takes out the copy its agent saved within a minute (a
    /// login typed on a machine stays).
    Rm,
}

#[derive(Debug, Subcommand)]
pub enum SyncCmd {
    /// List the copies of a synced file the server keeps (the current one and up to 10
    /// earlier, deleted ones included), or with --version make one current again: every
    /// machine takes it on its next pass.
    #[command(group(ArgGroup::new("what").required(true).args(["path", "deleted_since"])))]
    Restore {
        /// The profile id, e.g. claude-personal.
        profile: String,
        /// The file's bundle path, e.g. memory/<repo>/MEMORY.md or config/settings.json.
        path: Option<String>,
        /// The copy to bring back (its number in the list).
        #[arg(long, requires = "path")]
        version: Option<u64>,
        /// Instead of one file: bring back every file deleted since this time (RFC 3339, e.g.
        /// 2026-12-18T09:00:00Z), after a mass deletion was confirmed by mistake.
        #[arg(long, value_name = "TIME", conflicts_with_all = ["path", "version"])]
        deleted_since: Option<String>,
    },
}

#[derive(Debug, Subcommand)]
pub enum ServiceCmd {
    /// Install (or replace) the service with these `run` options and start it.
    Install(RunArgs),
    /// Stop the service and remove it.
    Uninstall,
}

#[derive(Debug, Args)]
pub struct RunArgs {
    /// Port to listen on.
    #[arg(long, default_value_t = DEFAULT_PORT)]
    pub port: u16,
    /// IP address to bind.
    #[arg(long, default_value_t = IpAddr::V4(Ipv4Addr::LOCALHOST))]
    pub bind: IpAddr,
    /// Host or IP clients reach the server by; added to the certificate (repeatable). Replaces
    /// the list from earlier runs; omit to keep it.
    #[arg(long, value_name = "HOST")]
    pub advertise: Vec<String>,
    /// The pool machines' inference is relayed to: one on this host (`http://127.0.0.1:PORT`)
    /// or any over https. Default: this host's pool per `config.toml`, else its `[fleet]
    /// inference_url` when that is on this host or https.
    #[arg(long, value_name = "URL")]
    pub pool: Option<String>,
}

/// Where a join code tells the joiner to connect.
#[derive(Debug, Args)]
pub struct Target {
    /// Server URL to put in the code (default: https://<first advertised host or 127.0.0.1>:PORT).
    #[arg(long)]
    pub url: Option<String>,
    /// Port of the server, for the default URL (default: the port it last ran on, else 3470).
    #[arg(long)]
    pub port: Option<u16>,
    /// How the joiner trusts the server: `pinned` to this server's own certificate, or `system`
    /// (needs a URL) for a server behind a reverse proxy with a publicly trusted certificate:
    /// the system's certificate authorities and the URL's host name. Default: the saved join
    /// URL's (`pooltime server join-url`), else pinned.
    #[arg(long, value_enum)]
    pub trust: Option<TrustArg>,
}

/// What a machine's setup script does, chosen with its join code.
#[derive(Debug, Args)]
pub struct SetupArgs {
    /// Placement role.
    #[arg(long, value_parser = ["heavy", "light"])]
    pub role: Option<String>,
    /// Sessions the machine takes at once.
    #[arg(long, value_name = "N")]
    pub capacity: Option<u32>,
    /// A repo to clone into ~/git/NAME and offer (repeatable).
    #[arg(long = "repo", value_name = "NAME=GIT_URL", value_parser = crate::fleet::setup::parse_repo)]
    pub repos: Vec<crate::fleet::setup::RepoSpec>,
    /// The Claude Code profile (settings dir) the agent serves (default ~/.claude-personal, the
    /// fleet's profile id).
    #[arg(long, value_name = "DIR")]
    pub profile: Option<String>,
    /// Run the agent in the login session (iOS simulators, Android emulators) instead of as a
    /// headless service.
    #[arg(long)]
    pub gui: bool,
    /// `[user@]host` views attach with (default: the machine's user@hostname).
    #[arg(long, value_name = "TARGET")]
    pub ssh: Option<String>,
    /// Leave config sync off. By default every machine but a `light` one syncs the fleet's
    /// Claude settings, memory and MCP servers through this server as a joining machine.
    #[arg(long)]
    pub no_share: bool,
    /// Leave the fleet's secrets off, without asking. By default setup on a Mac asks whether it
    /// may use them: this server's Bitwarden login (`pooltime server secrets-login`) and, but on
    /// a `light` one, its secrets (`pooltime server secret`) in the profile the machine serves.
    #[arg(long)]
    pub no_secrets: bool,
}

impl SetupArgs {
    pub fn options(&self) -> crate::fleet::setup::SetupOptions {
        crate::fleet::setup::SetupOptions {
            role: self.role.clone(),
            capacity: self.capacity,
            repos: self.repos.clone(),
            profile: self.profile.clone(),
            gui: self.gui,
            ssh: self.ssh.clone(),
            no_share: self.no_share,
            no_secrets: self.no_secrets,
        }
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq, clap::ValueEnum)]
pub enum TrustArg {
    Pinned,
    System,
}

fn parse_weight(s: &str) -> Result<(String, crate::config::ProjectWeight), String> {
    let (p, w) = s
        .rsplit_once('=')
        .filter(|(p, _)| !p.trim().is_empty())
        .ok_or("expected PROJECT=heavy|medium|light|N")?;
    Ok((p.trim().to_owned(), crate::config::ProjectWeight::parse(w)?))
}

fn parse_time(s: &str) -> Result<(String, u64), String> {
    let (key, n) = s.split_once('=').ok_or("expected KEY=N")?;
    let key = key.trim();
    let n = n
        .trim()
        .parse::<u64>()
        .map_err(|_| format!("{n:?} is not a whole number"))?;
    crate::fleet::proto::CleanupTimes::default().set(key, Some(n))?;
    Ok((key.to_owned(), n))
}

/// `pooltime server cleanup`: change `[fleet.machines."MACHINE".cleanup]`, then list.
fn cleanup_times(
    paths: &Paths,
    machine: Option<String>,
    set: Vec<(String, u64)>,
    clear: Vec<String>,
) -> anyhow::Result<i32> {
    use crate::fleet::proto::CleanupTimes;
    let cleared = clear.iter().flat_map(|k| match k.as_str() {
        "all" => CleanupTimes::KEYS.map(str::to_owned).to_vec(),
        _ => vec![k.trim().to_owned()],
    });
    // What is cleared first, so `--clear all --set old_days=1` leaves just that one.
    let changes: Vec<(String, Option<u64>)> = cleared
        .map(|k| (k, None))
        .chain(set.into_iter().map(|(k, v)| (k, Some(v))))
        .collect();
    if let (Some(m), false) = (&machine, changes.is_empty()) {
        crate::fleet::server::machines::write_cleanup(paths, m, &changes)?;
        if !open_auth(&paths.fleet_dir())?
            .active_names(Role::Machine)?
            .contains(m.trim())
        {
            println!("note: no machine named {m} is in the fleet now (pooltime server tokens)");
        }
    }
    let machines = crate::config::Config::load_file(paths)?.fleet.machines;
    let shown: Vec<_> = machines
        .iter()
        .map(|(name, m)| (name, m.cleanup))
        .filter(|(name, t)| !t.is_empty() && machine.as_ref().is_none_or(|m| m.trim() == *name))
        .collect();
    for (name, written) in &shown {
        let counts = written.valid();
        match counts.is_empty() {
            true => println!("{name}: as its agent.toml says"),
            false => println!("{name}: {counts}"),
        }
        if counts != *written {
            println!(
                "  (config.toml says {written}: what is out of range doesn't count as written)"
            );
        }
    }
    if shown.is_empty() {
        match machine {
            Some(m) => println!("{m}: as its agent.toml says"),
            None => println!("no cleanup times set here (every machine's are its agent.toml's)"),
        }
    }
    Ok(0)
}

/// `pooltime server weights`: change `[fleet.weights]`, then list.
fn weights(
    paths: &Paths,
    set: Vec<(String, crate::config::ProjectWeight)>,
    clear: Vec<String>,
    apply: Vec<String>,
) -> anyhow::Result<i32> {
    use crate::fleet::server::weights::{self, WeightStore};
    let store = WeightStore::open(&paths.fleet_dir().join("fleet.db"))?;
    let current = |paths: &Paths| -> anyhow::Result<_> {
        Ok(crate::config::weight_map(
            &crate::config::Config::load_file(paths)?.fleet.weights,
        ))
    };
    for (project, w) in &set {
        weights::write(paths, project, Some(*w))?;
        println!("{project}: {}", w.label());
    }
    for project in &clear {
        weights::write(paths, project, None)?;
        println!("{project}: cleared (medium)");
    }
    if !apply.is_empty() {
        let rows = store.rows(&current(paths)?)?;
        for project in &apply {
            let Some(s) = rows
                .iter()
                .find(|r| &r.project == project)
                .and_then(|r| r.suggested)
            else {
                eprintln!("no suggestion for {project}");
                return Ok(1);
            };
            let w = crate::config::ProjectWeight::checked(s).map_err(anyhow::Error::msg)?;
            weights::write(paths, project, Some(w))?;
            println!("{project}: {}", w.label());
        }
    }
    let rows = store.rows(&current(paths)?)?;
    if rows.is_empty() {
        println!("no project weights set and nothing sampled yet (every project is medium)");
        return Ok(0);
    }
    println!(
        "{:<32} {:<14} {:>8} {:>8}  SUGGESTED",
        "PROJECT", "WEIGHT", "OBSERVED", "SESSIONS"
    );
    for r in rows {
        let weight = if r.configured {
            format!("{} ({})", r.class, r.weight)
        } else {
            format!("{} (default)", r.class)
        };
        let observed = r.observed.map_or("-".into(), |o| format!("{o:.1}"));
        let suggested = r.suggested_class.as_deref().map_or(String::new(), |c| {
            format!("{c}: pooltime server weights --apply {}", r.project)
        });
        println!(
            "{:<32} {:<14} {:>8} {:>8}  {suggested}",
            r.project, weight, observed, r.sessions
        );
    }
    Ok(0)
}

fn parse_role(s: &str) -> anyhow::Result<Role> {
    Role::parse(s)
}

pub async fn run(paths: &Paths, cmd: ServerCmd) -> anyhow::Result<i32> {
    let dir = paths.fleet_dir();
    match cmd {
        ServerCmd::Run(args) => run_server(paths, args).await,
        ServerCmd::AddMachine {
            name,
            target,
            setup,
        } => {
            let opts = setup.options();
            opts.validate()?;
            add(paths, Role::Machine, &name, &target, false, Some(&opts))?;
            Ok(0)
        }
        ServerCmd::JoinUrl { url, trust, clear } => {
            if clear {
                let had = SavedJoin::clear(&dir)?;
                println!(
                    "{}",
                    if had {
                        "join URL forgotten: codes carry the first advertised host again"
                    } else {
                        "no join URL saved"
                    }
                );
                return Ok(0);
            }
            if let Some(url) = url {
                let trust = trust.unwrap_or(TrustArg::Pinned);
                match trust {
                    TrustArg::System => {
                        check_system_url(&url).map_err(|e| anyhow::anyhow!("{e}"))?
                    }
                    TrustArg::Pinned if !url.starts_with("https://") => {
                        anyhow::bail!("the join URL must be https://")
                    }
                    TrustArg::Pinned => {}
                }
                SavedJoin {
                    url: url.trim_end_matches('/').to_string(),
                    trust: match trust {
                        TrustArg::Pinned => SavedTrust::Pinned,
                        TrustArg::System => SavedTrust::System,
                    },
                }
                .save(&dir)?;
            }
            let material = tls::load_or_create(&dir.join("tls"), None)?;
            let (url, system) = JoinTarget::under(&dir, &[], None, &material).current();
            let from = if SavedJoin::load(&dir).is_some() {
                "saved"
            } else {
                "the first advertised host; save another with `pooltime server join-url URL`"
            };
            println!(
                "join codes carry {url} ({} trust; {from})",
                if system { "system" } else { "pinned" }
            );
            Ok(0)
        }
        ServerCmd::AddView {
            name,
            admin,
            qr,
            target,
        } => {
            let role = if admin { Role::Admin } else { Role::View };
            add(paths, role, &name, &target, qr, None)?;
            Ok(0)
        }
        ServerCmd::Promote { name } => {
            open_auth(&dir)?.promote(&name)?;
            println!("{name} is now an admin (it may onboard machines): its token's role is admin now, so `pooltime server revoke {name}` or `pooltime server revoke {name} --role admin` takes it away, not `--role view`");
            Ok(0)
        }
        ServerCmd::Revoke { name, role } => {
            let auth = open_auth(&dir)?;
            let codes = auth
                .pending_codes()?
                .iter()
                .filter(|c| c.name == name && role.is_none_or(|r| r == c.role))
                .count();
            let revoked = auth.revoke_roles(&name, role)?;
            if revoked.is_empty() && codes > 0 {
                println!("{name} had not joined yet: its join code no longer works");
                return Ok(0);
            }
            if revoked.is_empty() {
                match role {
                    Some(r) => eprintln!("no active {} token named {name}", r.as_str()),
                    None => eprintln!("no active token named {name}"),
                }
                return Ok(1);
            }
            let roles: Vec<&str> = revoked.iter().map(|r| r.as_str()).collect();
            println!("revoked {name} ({})", roles.join(", "));
            // A machine joined again under this name starts without the MCP adopt permission.
            if role.is_none_or(|r| r == Role::Machine)
                && dir.join(crate::fleet::server::mcp::DB_FILE).exists()
            {
                if let Ok(store) = crate::fleet::server::mcp::McpStore::open(&dir) {
                    let _ = store.allow_adopter(&name, None, false);
                }
            }
            // Nor may it publish its sign-ins as secrets.
            if role.is_none_or(|r| r == Role::Machine)
                && dir.join(crate::fleet::server::sync::DB_FILE).exists()
            {
                if let Ok(store) = crate::fleet::server::sync::SyncStore::open(&dir) {
                    let _ = store.allow_secret_adopter(&name, false, crate::util::now_ms());
                }
            }
            Ok(0)
        }
        ServerCmd::Service(ServiceCmd::Install(args)) => {
            let mut argv = vec![
                "server".to_string(),
                "run".into(),
                "--port".into(),
                args.port.to_string(),
                "--bind".into(),
                args.bind.to_string(),
            ];
            for a in &args.advertise {
                argv.extend(["--advertise".to_string(), a.clone()]);
            }
            if let Some(p) = &args.pool {
                crate::fleet::server::local_pool::LocalPool::new(p)?;
                argv.extend(["--pool".to_string(), p.clone()]);
            }
            let job = service::Job::new(service::Role::Server);
            let at = match service::install(&job, &argv, paths, Default::default())? {
                service::Installed::Started(at)
                | service::Installed::NeedsRoot { definition: at, .. } => at,
            };
            println!(
                "fleet server service installed and started ({})",
                at.display()
            );
            Ok(0)
        }
        ServerCmd::Service(ServiceCmd::Uninstall) => {
            let job = service::Job::new(service::Role::Server);
            let (had, _) = service::uninstall(&job, paths, Default::default())?;
            println!(
                "{}",
                if had {
                    "fleet server service removed"
                } else {
                    "no fleet server service installed"
                }
            );
            Ok(0)
        }
        ServerCmd::Weights { set, clear, apply } => weights(paths, set, clear, apply),
        ServerCmd::Cleanup {
            machine,
            set,
            clear,
        } => cleanup_times(paths, machine, set, clear),
        ServerCmd::PushTest { view } => {
            // The same file the fleet server reads (`push_cfg`), but a broken one is an error here.
            let cfg = crate::config::Config::load_file(paths)?.fleet.push;
            let auth = open_auth(&dir)?;
            match crate::fleet::server::push::send_test(&cfg, &auth, &view).await {
                Ok(tally) => {
                    println!("{tally}");
                    Ok(if tally.sent > 0 { 0 } else { 1 })
                }
                Err(e) => {
                    eprintln!("{e:#}");
                    Ok(1)
                }
            }
        }
        ServerCmd::Secret(cmd) => secret(&dir, cmd),
        ServerCmd::SecretsLogin(cmd) => secrets_login(&dir, cmd),
        ServerCmd::Mcp(cmd) => mcp(&dir, cmd).await,
        ServerCmd::Sync { cmd: None } => sync_status(&dir),
        ServerCmd::Sync {
            cmd:
                Some(SyncCmd::Restore {
                    profile,
                    path,
                    version,
                    deleted_since,
                }),
        } => match (path, deleted_since) {
            (_, Some(t)) => sync_restore_deleted(&dir, &profile, &t),
            (Some(path), None) => sync_restore(&dir, &profile, &path, version),
            (None, None) => anyhow::bail!("say which file, or --deleted-since TIME"),
        },
        ServerCmd::UpdatePolicy { target } => update_policy(paths, target),
        ServerCmd::SelfUpdate {
            check,
            yes,
            timer,
            restart_stale,
        } => {
            if let Some(on) = timer {
                println!("{}", crate::fleet::selfupdate::set_timer(paths, on)?);
                return Ok(0);
            }
            use std::io::IsTerminal;
            let (_, method) = crate::cli::update::this_install()?;
            let ctx = crate::fleet::selfupdate::Ctx {
                current: crate::version::Version::parse(env!("CARGO_PKG_VERSION"))
                    .context("own version")?,
                method,
                policy: crate::fleet::server::update::load(&dir)?,
                tty: std::io::stdin().is_terminal(),
                now_ms: crate::util::now_ms(),
                restart_stale,
            };
            let sys = crate::fleet::selfupdate::RealSys {
                paths: paths.clone(),
            };
            let mut out = std::io::stdout();
            crate::fleet::selfupdate::self_update(&sys, &ctx, check, yes, &mut out).await
        }
        ServerCmd::Tokens { all } => {
            let auth = open_auth(&dir)?;
            let tokens = auth.list()?;
            let versions = crate::fleet::server::update::read_versions(&dir);
            let lines = token_lines(&tokens, all, &versions);
            let pending = auth.pending_codes()?;
            if lines.is_empty() && pending.is_empty() {
                println!(
                    "no machine or view has joined yet (pooltime server add-machine NAME, or \
                     add-view NAME)"
                );
            }
            for line in lines {
                println!("{line}");
            }
            for c in pending {
                println!("{:<24} {:<8} join code pending", c.name, c.role.as_str());
            }
            Ok(0)
        }
    }
}

/// `pooltime server secret …`.
fn secret(dir: &std::path::Path, cmd: SecretCmd) -> anyhow::Result<i32> {
    let store = crate::fleet::server::sync::SyncStore::open(dir)?;
    match cmd {
        SecretCmd::Set { name, machines } => {
            anyhow::ensure!(
                crate::fleet::sync::valid_secret_name(&name),
                "{name}: a secret name is an environment variable name (A-Z, 0-9, _), and not the pool's own key or endpoint"
            );
            let value = read_secret_value(&name)?;
            store.set_secret(&name, &value, &machines, crate::util::now_ms())?;
            if machines.is_empty() {
                println!(
                    "{name} set; agents that take secrets put it in their settings within a minute"
                );
            } else {
                println!(
                    "{name} set for {}; their agents put it in their settings within a minute",
                    machines.join(", ")
                );
            }
            Ok(0)
        }
        SecretCmd::List => {
            let rows = store.secret_names()?;
            if rows.is_empty() {
                println!("no secrets");
            }
            for r in rows {
                let to = if r.machines.is_empty() {
                    "every machine".to_owned()
                } else {
                    r.machines.join(", ")
                };
                let from = match &r.adopted {
                    Some((m, tool)) => format!("  adopted from {m} ({tool})"),
                    None => String::new(),
                };
                println!("{:<40} set {}  for {to}{from}", r.name, when(r.updated_ms));
            }
            let adopters = store.secret_adopters()?;
            if !adopters.is_empty() {
                println!("may adopt their own sign-ins: {}", adopters.join(", "));
            }
            Ok(0)
        }
        SecretCmd::AllowAdopt { machine, off } => {
            anyhow::ensure!(
                off || open_auth(dir)?
                    .active_names(Role::Machine)?
                    .contains(&machine),
                "no machine named {machine} holds an active token (pooltime server tokens)"
            );
            store.allow_secret_adopter(&machine, !off, crate::util::now_ms())?;
            if off {
                println!("{machine} may no longer publish its sign-ins as secrets");
            } else {
                println!(
                    "{machine} may publish its own command-line sign-ins as secrets for every \
                     machine (pooltime agent credentials adopt there), hand its MCP sign-ins to \
                     the broker (pooltime agent mcp adopt there) and share its Bitwarden login \
                     (pooltime secrets share there), the one every machine's deploys use. \
                     Anyone holding its token can do the same; revoking it takes this away"
                );
            }
            Ok(0)
        }
        SecretCmd::Rm { name } => {
            if store.remove_secret(&name)? {
                println!("{name} removed; agents take it out of their settings within a minute");
                Ok(0)
            } else {
                eprintln!("no secret named {name}");
                Ok(1)
            }
        }
    }
}

/// `pooltime server secrets-login …`: works on `sync.db` directly; the running server hands the
/// login out.
fn secrets_login(dir: &std::path::Path, cmd: SecretsLoginCmd) -> anyhow::Result<i32> {
    let store = crate::fleet::server::sync::SyncStore::open(dir)?;
    match cmd {
        SecretsLoginCmd::Set { stdin } => {
            use std::io::IsTerminal;
            let creds = if stdin {
                super::secrets::read_lines(&mut std::io::stdin().lock())?
            } else if std::io::stdin().is_terminal() {
                println!(
                    "The fleet account's Bitwarden API key and master password (nothing is shown \
                     as you type):"
                );
                super::secrets::prompt()?
            } else {
                anyhow::bail!(
                    "pooltime server secrets-login set asks for the login on a terminal; without \
                     one, pass --stdin and give three lines: client_id, client_secret, master \
                     password"
                );
            };
            let login = crate::fleet::proto::SecretsLogin {
                client_id: creds.client_id.into_inner(),
                client_secret: creds.client_secret.into_inner(),
                password: creds.password.into_inner(),
            };
            if store.set_secrets_login(&login, "", crate::util::now_ms())? {
                println!(
                    "Bitwarden login set; every machine that takes it saves it within a minute"
                );
            } else {
                println!("the server already has this Bitwarden login");
            }
            Ok(0)
        }
        SecretsLoginCmd::Status => {
            match store.secrets_login_info()? {
                None => println!(
                    "no Bitwarden login: pooltime server secrets-login set, or pooltime secrets \
                     share on a machine that has one"
                ),
                Some((ms, source)) if source.is_empty() => {
                    println!("Bitwarden login set {} (here)", when(ms))
                }
                Some((ms, source)) => {
                    println!("Bitwarden login set {} (shared by {source})", when(ms))
                }
            }
            let fetched = store.login_fetched_by()?;
            if !fetched.is_empty() {
                println!("fetched by: {}", fetched.join(", "));
            }
            let adopters = store.secret_adopters()?;
            if !adopters.is_empty() {
                println!("may share theirs: {}", adopters.join(", "));
            }
            Ok(0)
        }
        SecretsLoginCmd::Rm => {
            if store.remove_secrets_login()? {
                println!(
                    "Bitwarden login removed; machines take out the copy their agent saved within \
                     a minute"
                );
                Ok(0)
            } else {
                eprintln!("no Bitwarden login to remove");
                Ok(1)
            }
        }
    }
}

/// This server's public base URL, as join codes carry it (the saved join URL first).
fn public_base(dir: &std::path::Path) -> anyhow::Result<String> {
    let material = tls::load_or_create(&dir.join("tls"), None)?;
    Ok(JoinTarget::under(dir, &[], None, &material).current().0)
}

/// `pooltime server mcp …`: works on `mcp.db` directly; the running server serves the callback
/// and the proxy.
async fn mcp(dir: &std::path::Path, cmd: McpCmd) -> anyhow::Result<i32> {
    use crate::fleet::server::mcp as broker;
    let store = broker::McpStore::open(dir)?;
    keep_owner(dir);
    match cmd {
        McpCmd::Login {
            name,
            url,
            profile,
            client_id,
            client_secret,
            scope,
            repo,
            callback_port,
        } => {
            let repo = repo.as_deref().map(broker::repo_key_arg).transpose()?;
            let client_secret = if client_secret {
                Some(read_secret_value("the client secret")?)
            } else {
                None
            };
            let base = public_base(dir)?;
            if callback_port.is_none()
                && (!base.starts_with("https://") || base.contains("127.0.0.1"))
            {
                eprintln!(
                    "note: the browser comes back to {base}; set the public URL first if that \
                     isn't reachable from your browser (pooltime server join-url URL --trust system)"
                );
            }
            if let Some(r) = &repo {
                println!("{name} is bound to {r}: machines use it in that repo only");
            }
            let req = crate::fleet::proto::McpLoginRequest {
                url,
                client_id,
                client_secret,
                scope,
                repo,
                callback_port,
            };
            let b = broker::Broker::open(dir)?;
            keep_owner(dir);
            let redirect = match callback_port {
                Some(port) => broker::local_redirect_uri(port),
                None => broker::redirect_uri(&base),
            };
            let replaces_url = store
                .grant_at(&profile, &name, req.repo.as_deref().unwrap_or(""))?
                .map(|g| g.url);
            let (link, expires) =
                broker::start_login(&b, &profile, &name, &req, &redirect, replaces_url).await?;
            if callback_port.is_some() {
                println!(
                    "Open this link in a browser to sign the fleet server in to {name} (until {}):\n\n{link}\n",
                    when(expires)
                );
                println!(
                    "The browser then ends on {redirect}?code=… (a page that doesn't load here): \
                     copy that whole address and run `pbpaste | pooltime server mcp finish` (or \
                     paste it when it asks), within 10 minutes.\n\
                     (On a machine with the browser, `pooltime agent mcp login {name}` does all \
                     of this in one step.)"
                );
            } else {
                print_login_link(&name, &link, expires);
            }
            Ok(0)
        }
        McpCmd::Finish => {
            let pasted = super::agent::read_pasted_address()?;
            let p = broker::parse_callback(&pasted)?;
            let b = broker::Broker::open(dir)?;
            keep_owner(dir);
            match broker::finish_login(&b, &p.state, p.code.as_deref(), p.error.as_deref()).await {
                broker::Callback::SignedIn {
                    profile,
                    name,
                    repo,
                } => {
                    let at = if repo.is_empty() {
                        String::new()
                    } else {
                        format!(" (repo {repo})")
                    };
                    println!(
                        "signed in to {name}{at} for {profile}; machines using the broker have it within a minute"
                    );
                    Ok(0)
                }
                broker::Callback::UnknownState => {
                    eprintln!("this sign-in is unknown, already used or expired: start it again");
                    Ok(1)
                }
                broker::Callback::Failed(why) => {
                    eprintln!("the sign-in failed: {why}");
                    Ok(1)
                }
            }
        }
        McpCmd::List => {
            print_brokered(&store.list(None, true)?);
            let adopters = store.adopters()?;
            let mut list: Vec<String> =
                adopters.iter().map(|(m, p)| format!("{m} ({p})")).collect();
            // The machine the owner signs in on (`secret allow-adopt`) may add names of every
            // profile.
            if let Ok(sync) = crate::fleet::server::sync::SyncStore::open(dir) {
                for m in sync.secret_adopters().unwrap_or_default() {
                    list.push(format!("{m} (the profiles it serves: secret allow-adopt)"));
                }
            }
            if !list.is_empty() {
                println!("may adopt their own sign-ins: {}", list.join(", "));
            }
            // Names added under the sign-in machine's grant alone (no `mcp allow-adopt`).
            if let Ok(sync) = crate::fleet::server::sync::SyncStore::open(dir) {
                let signs_in = sync.secret_adopters().unwrap_or_default();
                let by_grant: Vec<String> = store
                    .list(None, true)?
                    .iter()
                    .filter_map(|r| {
                        let m = r.adopted_from.as_ref()?;
                        (signs_in.contains(m)
                            && !adopters.iter().any(|(am, ap)| am == m && *ap == r.profile))
                        .then(|| format!("{} ({}, from {m})", r.name, r.profile))
                    })
                    .collect();
                if !by_grant.is_empty() {
                    println!(
                        "added by the sign-in machine (secret allow-adopt): {}",
                        by_grant.join(", ")
                    );
                }
            }
            Ok(0)
        }
        McpCmd::AllowAdopt {
            machine,
            profile,
            off,
        } => {
            anyhow::ensure!(
                off || open_auth(dir)?
                    .active_names(Role::Machine)?
                    .contains(&machine),
                "no machine named {machine} holds an active token (pooltime server tokens)"
            );
            store.allow_adopter(&machine, Some(&profile), !off)?;
            if off {
                println!(
                    "{machine} may no longer hand new MCP sign-ins of {profile} to the broker"
                );
            } else {
                println!(
                    "{machine} may hand its own MCP sign-ins of {profile} to the broker \
                     (pooltime agent mcp adopt there); revoking it takes this away"
                );
            }
            Ok(0)
        }
        McpCmd::Logout {
            name,
            profile,
            repo,
        } => {
            let repo = repo
                .as_deref()
                .map(broker::repo_key_arg)
                .transpose()?
                .unwrap_or_default();
            let at = if repo.is_empty() {
                String::new()
            } else {
                format!(" ({repo})")
            };
            if store.remove_at(&profile, &name, &repo)? {
                println!("{name}{at} signed out; machines take it out within a minute");
                Ok(0)
            } else {
                eprintln!("no sign-in for {name}{at} in {profile}");
                Ok(1)
            }
        }
        McpCmd::CallbackUrl => {
            println!("{}", broker::redirect_uri(&public_base(dir)?));
            Ok(0)
        }
    }
}

/// Keep `mcp.db` (and the refresh locks) owned by whoever owns the fleet dir, the server's
/// service user: a `sudo pooltime server mcp …` would otherwise leave a root-owned file the
/// running server can't write. Not root: warn when it differs.
fn keep_owner(dir: &std::path::Path) {
    use std::os::unix::fs::MetadataExt;
    let Ok(d) = std::fs::metadata(dir) else {
        return;
    };
    for f in [
        dir.join(crate::fleet::server::mcp::DB_FILE),
        dir.join("mcp-locks"),
    ] {
        let Ok(m) = std::fs::metadata(&f) else {
            continue;
        };
        if m.uid() == d.uid() {
            continue;
        }
        if crate::fsutil::uid() == 0 {
            let _ = std::os::unix::fs::chown(&f, Some(d.uid()), Some(d.gid()));
        } else {
            eprintln!(
                "warning: {} isn't owned by the fleet dir's owner; the server may not be able to use it",
                f.display()
            );
        }
    }
}

/// The sign-in link and what to do with it.
pub(crate) fn print_login_link(name: &str, link: &str, expires_ms: u64) {
    println!(
        "Open this link on any device to sign the fleet server in to {name} (until {}):\n",
        when(expires_ms)
    );
    println!("{link}\n");
    println!("Then check with: pooltime server mcp list (or pooltime agent mcp list)");
}

/// `mcp list`'s lines.
pub(crate) fn print_brokered(rows: &[crate::fleet::proto::McpBrokered]) {
    if rows.is_empty() {
        println!("no MCP servers brokered (pooltime server mcp login NAME --url URL)");
    }
    for r in rows {
        println!("{}", brokered_line(r));
    }
}

/// One `mcp list` line. The URL is shown without its query or user info (either may hold a key).
fn brokered_line(r: &crate::fleet::proto::McpBrokered) -> String {
    let expires = if r.expires_ms == 0 {
        "expiry unknown".to_owned()
    } else {
        format!("token until {}", when(r.expires_ms))
    };
    let why = r
        .error
        .as_deref()
        .filter(|_| r.status != "ok")
        .map(|e| format!(" ({e})"))
        .unwrap_or_default();
    let mut repo = r
        .repo
        .as_deref()
        .map(|k| format!("  repo {k}"))
        .unwrap_or_default();
    if let Some(m) = &r.adopted_from {
        repo.push_str(&format!("  adopted from {m}"));
    }
    format!(
        "{:<20} {:<16} {:<12}{why}  {expires}, refreshed {}  {}{repo}",
        r.name,
        r.profile,
        r.status,
        when(r.updated_ms),
        crate::fleet::agent::mcp_login::shown(&r.url)
    )
}

/// A secret's value from stdin: a hidden prompt on a terminal, else everything piped in (one
/// trailing newline dropped).
pub(crate) fn read_secret_value(name: &str) -> anyhow::Result<String> {
    use std::io::{IsTerminal, Read};
    let value = if std::io::stdin().is_terminal() {
        rpassword::prompt_password(format!("value for {name} (not shown): "))?
    } else {
        let mut v = String::new();
        std::io::stdin().read_to_string(&mut v)?;
        let v = v.strip_suffix('\n').unwrap_or(&v);
        v.strip_suffix('\r').unwrap_or(v).to_owned()
    };
    anyhow::ensure!(!value.is_empty(), "no value on stdin");
    Ok(value)
}

/// `ms` since the epoch as an RFC 3339 UTC time.
pub(crate) fn when(ms: u64) -> String {
    time::OffsetDateTime::from_unix_timestamp_nanos(i128::from(ms) * 1_000_000)
        .ok()
        .and_then(|t| {
            t.format(&time::format_description::well_known::Rfc3339)
                .ok()
        })
        .unwrap_or_else(|| "?".into())
}

/// `pooltime server sync`: each profile's bundle and its conflict copies.
fn sync_status(dir: &std::path::Path) -> anyhow::Result<i32> {
    let store = crate::fleet::server::sync::SyncStore::open(dir)?;
    let profiles = store.summary()?;
    if profiles.is_empty() {
        println!("no config synced yet (on a machine: pooltime agent share --server --seed)");
    }
    for p in profiles {
        println!(
            "{}: {} files ({} deleted), last change {} by {}",
            p.profile,
            p.files,
            p.deleted,
            when(p.last_ms),
            p.last_machine
        );
        let conflicts = store.conflicts(&p.profile);
        if !conflicts.is_empty() {
            println!(
                "  {} conflict copies in {}:",
                conflicts.len(),
                store.conflicts_dir().join(&p.profile).display()
            );
            for c in conflicts {
                println!("    {c}");
            }
        }
    }
    Ok(0)
}

/// `pooltime server sync restore PROFILE --deleted-since TIME`.
fn sync_restore_deleted(dir: &std::path::Path, profile: &str, time: &str) -> anyhow::Result<i32> {
    let t = time::OffsetDateTime::parse(time, &time::format_description::well_known::Rfc3339)
        .map_err(|_| anyhow::anyhow!("{time}: not an RFC 3339 time (e.g. 2026-12-18T09:00:00Z)"))?;
    let since_ms = u64::try_from(t.unix_timestamp_nanos() / 1_000_000).unwrap_or(0);
    let store = crate::fleet::server::sync::SyncStore::open(dir)?;
    let restored = store.restore_deleted_since(profile, since_ms, crate::util::now_ms())?;
    if restored.is_empty() {
        println!("nothing of {profile} was deleted since {time}");
    }
    for (path, seq) in &restored {
        println!("restored {path} as {seq}");
    }
    if !restored.is_empty() {
        println!("machines take them on their next pass");
    }
    Ok(0)
}

/// `pooltime server sync restore`: a file's copies, or one made current again.
fn sync_restore(
    dir: &std::path::Path,
    profile: &str,
    path: &str,
    version: Option<u64>,
) -> anyhow::Result<i32> {
    let store = crate::fleet::server::sync::SyncStore::open(dir)?;
    match version {
        None => {
            let versions = store.versions(profile, path)?;
            if versions.is_empty() {
                eprintln!("{profile} has no file {path} (see pooltime server sync)");
                return Ok(1);
            }
            for v in versions {
                println!(
                    "{:>8}  {}  {:<20} {}{}",
                    v.seq,
                    when(v.edited_ms),
                    v.machine,
                    if v.deleted {
                        "deleted".to_owned()
                    } else {
                        format!("{} bytes", v.bytes)
                    },
                    if v.current { "  (current)" } else { "" }
                );
            }
            println!("bring one back with --version <number>");
            Ok(0)
        }
        Some(seq) => {
            let new = store.restore(profile, path, seq, crate::util::now_ms())?;
            println!("{path} restored from {seq} as {new}; machines take it on their next pass");
            Ok(0)
        }
    }
}

/// `server tokens` lines: live tokens, and revoked ones only with `all` (else a count of them).
/// `pooltime server update-policy`: set the policy, then show it with every machine's versions.
fn update_policy(
    paths: &Paths,
    target: Option<crate::fleet::server::update::Policy>,
) -> anyhow::Result<i32> {
    use crate::fleet::server::update::{self, Policy};
    let dir = &paths.fleet_dir();
    if let Some(p) = &target {
        update::save(dir, p)?;
    }
    let policy = update::load(dir)?;
    let own = env!("CARGO_PKG_VERSION");
    println!(
        "target: {}",
        match &policy {
            Policy::Server => format!("server (this server's own version; this binary is {own})"),
            Policy::Latest => "latest (the newest release)".into(),
            Policy::Pinned(v) => format!("{v} (pinned)"),
        }
    );
    if target.is_some() {
        println!("saved; a running server tells its machines with their next report");
    }
    let timer = if crate::fleet::selfupdate::timer_on(paths) {
        "timer on"
    } else {
        "timer off (pooltime server self-update --timer on)"
    };
    match crate::fleet::selfupdate::load(dir) {
        Some(a) => println!(
            "self-update: {timer}; last {} → {} at {}: {}",
            a.from,
            a.to,
            when(a.at_ms),
            a.result
        ),
        None => println!("self-update: {timer}"),
    }
    let versions = update::read_versions(dir);
    if versions.is_empty() {
        println!("no machine has reported its versions yet");
    }
    for (name, v) in &versions {
        println!("{name:<24} {}", update::versions_line(v));
    }
    Ok(0)
}

fn token_lines(
    tokens: &[crate::fleet::server::auth::TokenRow],
    all: bool,
    versions: &std::collections::BTreeMap<String, crate::fleet::server::update::MachineVersions>,
) -> Vec<String> {
    let mut lines = Vec::new();
    let mut hidden = 0;
    for t in tokens {
        let state = if t.revoked_at.is_some() {
            if !all {
                hidden += 1;
                continue;
            }
            "revoked"
        } else {
            "active"
        };
        let mut line = format!("{:<24} {:<8} {state}", t.name, t.role.as_str());
        if t.role == Role::Machine && t.revoked_at.is_none() {
            if let Some(v) = versions.get(&t.name) {
                line.push_str(&format!(
                    "  {}",
                    crate::fleet::server::update::versions_line(v)
                ));
            }
        }
        lines.push(line);
    }
    if hidden > 0 {
        lines.push(format!("({hidden} revoked not shown: --all lists them)"));
    }
    lines
}

fn open_auth(dir: &std::path::Path) -> anyhow::Result<FleetAuth> {
    FleetAuth::open(&dir.join("fleet.db"))
}

fn add(
    paths: &Paths,
    role: Role,
    name: &str,
    target: &Target,
    qr: bool,
    setup: Option<&crate::fleet::setup::SetupOptions>,
) -> anyhow::Result<()> {
    let dir = paths.fleet_dir();
    let material = tls::load_or_create(&dir.join("tls"), None)?;
    let server = JoinTarget::under(&dir, &[], target.port, &material);
    let (url, system) = match (&target.url, target.trust) {
        (Some(u), t) => (u.clone(), t == Some(TrustArg::System)),
        (None, Some(TrustArg::System)) => match server.current() {
            (u, true) => (u, true),
            _ => anyhow::bail!("--trust system needs --url: the public https URL the proxy serves (e.g. https://fleet.example.com), or save one with `pooltime server join-url URL --trust system`"),
        },
        (None, Some(TrustArg::Pinned)) => (server.url.clone(), false),
        (None, None) => server.current(),
    };
    if system {
        check_system_url(&url).map_err(|e| anyhow::anyhow!("--url: {e}"))?;
    }
    let trust = if system {
        CodeTrust::System
    } else {
        CodeTrust::Pinned(&material.fingerprint)
    };
    let auth = open_auth(&dir)?;
    let setup_json = setup.map(serde_json::to_string).transpose()?;
    let code =
        auth.create_join_code_with(role, name, JOIN_TTL, &url, trust, setup_json.as_deref())?;
    println!("{code}");
    // stdout keeps only the code, so `$(pooltime server add-view …)` still captures it.
    if qr {
        eprintln!("\n{}", qr_text(&code)?);
    }
    eprintln!("valid for 10 minutes, single use");
    if let Some(warning) = unreachable_warning(&url, &auth.join_hosts().unwrap_or_default()) {
        eprintln!("warning: {warning}");
    }
    if let Some(setup) = setup {
        if auth
            .active_names(Role::Machine)
            .unwrap_or_default()
            .contains(name)
        {
            eprintln!("warning: {name} is already an active machine. Its setup script skips the join on the machine joined as {name} (and drops this code), so running it there again is safe; joining any other machine with this code replaces {name}'s token, and the machine now running as {name} stops working");
        }
        let secret = crate::fleet::server::auth::JoinCode::decode(&code)?.code;
        let spki = (!system)
            .then_some(server.spki.as_str())
            .filter(|s| !s.is_empty());
        eprintln!("\nto set the machine up, run this on it (it installs pooltime and Claude Code, joins, configures the agent and its service, and {}):\n", setup.sync_summary());
        eprintln!(
            "   {}\n",
            crate::fleet::setup::one_liner(&url, &secret, spki, name)
        );
        eprintln!("the link is the join secret until the machine joins: paste it with the leading space, which keeps it out of shell history (bash with HISTCONTROL=ignorespace, zsh with HIST_IGNORE_SPACE)");
        eprintln!("before `| sh` you can add POOLTIME_SETUP_YES=1 (approve the sudo step), POOLTIME_SETUP_NO_SERVICE=1 (skip the service), POOLTIME_SETUP_NO_BREW=1 (no Homebrew: pooltime goes into ~/.local/bin), POOLTIME_SETUP_NO_SHARE=1 (no config sync), POOLTIME_SETUP_NO_SECRETS=1 (no secrets) or POOLTIME_SETUP_SECRETS=1 (the fleet's secrets, without asking)");
        eprintln!("or from an admin view: {}", onboard_hint(name, setup));
    }
    Ok(())
}

/// The `pooltime fleet onboard` line with the same options as the code (`--ssh`, when given, is
/// the target to reach).
fn onboard_hint(name: &str, setup: &crate::fleet::setup::SetupOptions) -> String {
    let word = |w: &str| {
        if w.chars()
            .all(|c| c.is_ascii_alphanumeric() || "-_./:=@~+,".contains(c))
        {
            w.to_string()
        } else {
            crate::fleet::setup::sh_quote(w)
        }
    };
    let target = setup.ssh.as_deref().unwrap_or("[user@]host");
    let mut line = format!("pooltime fleet onboard {target} --name {name}");
    if let Some(r) = &setup.role {
        line.push_str(&format!(" --role {r}"));
    }
    if let Some(c) = setup.capacity {
        line.push_str(&format!(" --capacity {c}"));
    }
    for r in &setup.repos {
        line.push_str(&format!(
            " --repo {}",
            word(&format!("{}={}", r.name, r.url))
        ));
    }
    if let Some(p) = &setup.profile {
        line.push_str(&format!(" --profile {}", word(p)));
    }
    if setup.gui {
        line.push_str(" --gui");
    }
    if setup.no_share {
        line.push_str(" --no-share");
    }
    if setup.no_secrets {
        line.push_str(" --no-secrets");
    }
    line
}

/// Why a code for `url` may not reach the server from another machine: its host is this host
/// only, or no client ever joined through it while others joined through `joined` hosts.
fn unreachable_warning(url: &str, joined: &[String]) -> Option<String> {
    let u = reqwest::Url::parse(url).ok()?;
    let host = u.host_str()?.trim_start_matches('[').trim_end_matches(']');
    if host.eq_ignore_ascii_case("localhost")
        || host
            .parse::<std::net::IpAddr>()
            .is_ok_and(|ip| ip.is_loopback())
    {
        return Some(format!(
            "the code points at {url}, which only this host reaches: run the server with --advertise HOST, or `pooltime server join-url URL`"
        ));
    }
    let authority = match u.port() {
        Some(p) => format!("{}:{p}", u.host_str()?),
        None => u.host_str()?.to_string(),
    };
    if joined.is_empty() || joined.iter().any(|h| h.eq_ignore_ascii_case(&authority)) {
        return None;
    }
    Some(format!(
        "the code points at {authority}, but machines and views joined through {} so far; if the machine can't reach {authority}, save the URL that works: `pooltime server join-url URL [--trust system]`",
        joined.join(", ")
    ))
}

/// `code` as a terminal QR code: Unicode half blocks (two modules per character row) with a
/// quiet zone. Light modules are drawn as blocks, so it scans on a dark terminal background.
fn qr_text(code: &str) -> anyhow::Result<String> {
    use qrcode::render::unicode::Dense1x2;
    let qr = qrcode::QrCode::with_error_correction_level(code, qrcode::EcLevel::L)
        .context("join code too long for a QR code")?;
    Ok(qr
        .render::<Dense1x2>()
        .dark_color(Dense1x2::Light)
        .light_color(Dense1x2::Dark)
        .quiet_zone(true)
        .build())
}

/// The config file's `[fleet]`, for its push section and more. An unreadable file turns pushes
/// off rather than failing the server.
fn file_fleet_cfg(paths: &Paths) -> Option<FleetCfg> {
    crate::config::Config::load_file(paths)
        .map(|c| c.fleet)
        .map_err(|e| {
            tracing::warn!(error = %format!("{e:#}"), "config unreadable; fleet push notifications are off");
        })
        .ok()
}

/// How long a stopping standalone server waits for relayed inference answers to end: within
/// systemd's default stop timeout (90 s), short enough that a restart (an update) keeps the
/// fleet's downtime brief. Machines' relays retry while it is down, then Claude Code does.
const STANDALONE_DRAIN: std::time::Duration = std::time::Duration::from_secs(60);

async fn run_server(paths: &Paths, args: RunArgs) -> anyhow::Result<i32> {
    use std::io::IsTerminal;
    let _ = tracing_subscriber::fmt()
        .with_env_filter(
            tracing_subscriber::EnvFilter::try_from_env(crate::logging::LOG_ENV)
                .unwrap_or_else(|_| "info".into()),
        )
        .with_ansi(std::io::stderr().is_terminal())
        .with_writer(std::io::stderr)
        .try_init();
    let file = file_fleet_cfg(paths);
    let unreadable = file.is_none();
    let file = file.unwrap_or_default();
    let mut hosted = Hosted::open(
        &paths.fleet_dir(),
        &FleetCfg {
            enabled: true,
            bind: args.bind,
            port: args.port,
            advertise: args.advertise,
            inference_url: None,
            direct: file.direct,
            direct_addresses: file.direct_addresses.clone(),
            // A standalone server runs no pool.
            pool_mcp: crate::config::PoolMcp::Off,
            push: file.push,
            weights: file.weights,
            start_on: file.start_on,
            machines: file.machines,
            mcp_adopt_refuse: file.mcp_adopt_refuse,
            lists: file.lists,
        },
    )?
    .with_config(paths);
    if unreadable {
        hosted = hosted.with_machines_unknown();
    }
    // Machines' inference goes to the pool on this host (or over https), never in plain text
    // across the network. Without `--pool`, the pool this host runs is looked for (again while
    // it doesn't answer).
    use crate::fleet::server::local_pool::LocalPool;
    let pool = match &args.pool {
        Some(url) => LocalPool::new(url)?,
        None => LocalPool::on_this_host(paths),
    };
    match pool.url() {
        Some(url) => println!("relaying machines' inference to the pool at {url}"),
        None => println!(
            "no pool found on this host yet: machines' inference is relayed once one answers"
        ),
    }
    let hosted = hosted.with_local_pool(pool, file.inference_url.clone());
    let in_flight = hosted.relays_in_flight();
    let addr = hosted.addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    println!("fleet server on https://{addr}");
    println!("certificate fingerprint {}", hosted.fingerprint);
    let signals =
        crate::server::shutdown::install_signals().context("installing signal handlers")?;
    tokio::select! {
        r = hosted.serve_on(listener) => {
            r.context("fleet server stopped")?;
            return Ok(0);
        }
        _ = signals.first() => {}
    }
    // The accept loop and the port are gone: open connections finish what they serve and take
    // nothing new. Relayed answers get a bounded time to end: until this process exits, the
    // service manager can't start the next server, so the whole fleet waits on it.
    if in_flight.count() > 0 {
        tracing::info!(
            relayed = in_flight.count(),
            "stopping: waiting for relayed inference to finish (signal again to stop now)"
        );
        tokio::select! {
            _ = in_flight.idle() => {}
            _ = tokio::time::sleep(STANDALONE_DRAIN) => {
                tracing::warn!(relayed = in_flight.count(), "drain timeout reached, stopping");
            }
            _ = signals.second() => {}
        }
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn cleanup_times_are_cleared_before_others_are_set() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        std::fs::create_dir_all(paths.fleet_dir()).unwrap();
        let go = |set: &[&str], clear: &[&str]| {
            let set = set.iter().map(|s| parse_time(s).unwrap()).collect();
            let clear = clear.iter().map(|s| s.to_string()).collect();
            cleanup_times(&paths, Some("mini".into()), set, clear).unwrap();
            let cfg = crate::config::Config::load_file(&paths).unwrap().fleet;
            let one = cfg.machines.get("mini").copied().unwrap_or_default();
            one.cleanup.to_string()
        };
        let both = go(&["unclaimed_hours=1", "old_days=1"], &[]);
        assert_eq!(both, "unclaimed_hours=1, old_days=1");
        assert_eq!(go(&["old_days=2"], &["all"]), "old_days=2");
        assert_eq!(go(&[], &["old_days"]), "");
        for bad in ["old_days", "old_days=x", "old_days=0", "mode=1"] {
            assert!(parse_time(bad).is_err(), "{bad}");
        }
    }

    #[test]
    fn a_config_that_cant_be_read_is_told_from_one_that_sets_nothing() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        assert!(file_fleet_cfg(&paths).is_some());
        std::fs::write(&paths.config, "[fleet").unwrap();
        assert!(file_fleet_cfg(&paths).is_none());
    }

    #[test]
    fn mcp_list_never_shows_a_key_in_a_url() {
        let r = crate::fleet::proto::McpBrokered {
            profile: "claude-personal".into(),
            name: "keyed".into(),
            url: "https://user:pw@k.example/mcp?key=placeholder".into(),
            status: "ok".into(),
            ..Default::default()
        };
        let line = brokered_line(&r);
        assert!(line.contains("https://k.example/mcp?…"), "{line}");
        assert!(
            !line.contains("placeholder") && !line.contains("pw@"),
            "{line}"
        );
    }

    #[test]
    fn the_onboard_hint_carries_the_codes_options() {
        use crate::fleet::setup::{RepoSpec, SetupOptions};
        assert_eq!(
            onboard_hint("mini-1", &SetupOptions::default()),
            "pooltime fleet onboard [user@]host --name mini-1"
        );
        let o = SetupOptions {
            role: Some("heavy".into()),
            capacity: Some(4),
            repos: vec![RepoSpec {
                name: "app".into(),
                url: "https://github.com/example/app.git".into(),
            }],
            profile: Some("~/.claude-personal".into()),
            gui: true,
            ssh: Some("me@mini-1.example.lan".into()),
            no_share: true,
            no_secrets: false,
        };
        assert_eq!(
            onboard_hint("mini-1", &o),
            "pooltime fleet onboard me@mini-1.example.lan --name mini-1 --role heavy --capacity 4 \
             --repo app=https://github.com/example/app.git --profile ~/.claude-personal --gui \
             --no-share"
        );
    }

    #[test]
    fn tokens_hide_revoked_rows_unless_all() {
        use crate::fleet::server::auth::TokenRow;
        let row = |name: &str, revoked: bool| TokenRow {
            name: name.into(),
            role: Role::Machine,
            created_at: 1,
            revoked_at: revoked.then_some(2),
        };
        let tokens = [row("mini-1", false), row("old", true), row("older", true)];
        let lines = token_lines(&tokens, false, &Default::default());
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("mini-1") && lines[0].ends_with("active"));
        assert_eq!(lines[1], "(2 revoked not shown: --all lists them)");
        let all = token_lines(&tokens, true, &Default::default());
        assert_eq!(all.len(), 3);
        assert!(all[2].starts_with("older") && all[2].ends_with("revoked"));
    }

    #[test]
    fn machine_tokens_list_the_versions_they_reported() {
        use crate::fleet::server::auth::TokenRow;
        use crate::fleet::server::update::MachineVersions;
        let row = |name: &str, role| TokenRow {
            name: name.into(),
            role,
            created_at: 1,
            revoked_at: None,
        };
        let versions = std::collections::BTreeMap::from([(
            "mini-1".to_string(),
            MachineVersions {
                pooltime: Some("1.20.0".into()),
                claude_code: Some("2.1.400".into()),
                ..Default::default()
            },
        )]);
        let lines = token_lines(
            &[row("mini-1", Role::Machine), row("phone", Role::View)],
            false,
            &versions,
        );
        assert!(
            lines[0].ends_with("active  pooltime 1.20.0 · Claude Code 2.1.400"),
            "{lines:?}"
        );
        assert!(lines[1].ends_with("active"), "{lines:?}");
    }

    #[test]
    fn join_url_brackets_ipv6_only() {
        use crate::fleet::server::join_url;
        assert_eq!(join_url("mini.local", 3470), "https://mini.local:3470");
        assert_eq!(join_url("10.0.0.5", 4000), "https://10.0.0.5:4000");
        assert_eq!(join_url("fd00::5", 3470), "https://[fd00::5]:3470");
        assert_eq!(join_url("[fd00::5]", 3470), "https://[fd00::5]:3470");
    }

    #[test]
    fn codes_pointing_where_nobody_joined_are_warned_about() {
        assert!(unreachable_warning("https://127.0.0.1:3470", &[]).is_some());
        assert!(unreachable_warning("https://localhost:3470", &[]).is_some());
        assert!(unreachable_warning("https://[::1]:3470", &[]).is_some());
        // Nobody joined yet: nothing to compare with.
        assert_eq!(unreachable_warning("https://10.0.0.5:3470", &[]), None);
        let joined = ["fleet.example.com".to_string()];
        assert_eq!(
            unreachable_warning("https://fleet.example.com", &joined),
            None
        );
        let w = unreachable_warning("https://10.0.0.5:3470", &joined).unwrap();
        assert!(
            w.contains("10.0.0.5:3470") && w.contains("fleet.example.com"),
            "{w}"
        );
    }

    #[test]
    fn system_trust_urls_need_https_and_a_host_name() {
        assert!(check_system_url("https://fleet.example.com").is_ok());
        assert!(check_system_url("https://fleet.example.com:8443/").is_ok());
        assert!(check_system_url("http://fleet.example.com").is_err());
        assert!(check_system_url("https://203.0.113.7").is_err());
        assert!(check_system_url("https://[2001:db8::1]").is_err());
        assert!(check_system_url("fleet.example.com").is_err());
    }

    #[test]
    fn qr_text_is_a_block_of_half_blocks_with_a_quiet_zone() {
        let code = crate::fleet::server::auth::JoinCode::pinned(
            "https://fleet.example.lan:3470",
            &"ab".repeat(32),
            "0123456789abcdef0123456789abcdef",
        )
        .encode();
        let text = qr_text(&code).unwrap();
        let lines: Vec<&str> = text.lines().collect();
        assert!(lines.len() > 10, "{text}");
        assert!(text.contains('▀') || text.contains('▄'), "{text}");
        let width = lines[0].chars().count();
        assert!(lines.iter().all(|l| l.chars().count() == width), "{text}");
        // Quiet zone: the first row and the edges are all light modules (full blocks here).
        assert!(lines[0].chars().all(|c| c == '█'), "{text}");
        assert!(lines[1..lines.len() - 1]
            .iter()
            .all(|l| l.starts_with("████") && l.ends_with("████")));
    }
}
