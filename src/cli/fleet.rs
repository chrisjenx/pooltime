//! `pooltime fleet`: manage the fleet from a joined admin view. `onboard` sets a machine up as
//! an agent over SSH ([`crate::fleet::onboard`]).

use std::time::Duration;

use clap::{Args, Subcommand};

use crate::config::Paths;
use crate::fleet::onboard::{self, FleetApi, Outcome, Plan, SetupScript, Ssh};
use crate::fleet::proto::MachineInfo;
use crate::fleet::retry::refused;
use crate::fleet::setup::{self, SetupOptions};
use crate::fleet::tls::Trust;
use crate::fleet::view::client::{Client, ViewConfig};

#[derive(Debug, Subcommand)]
pub enum FleetCmd {
    /// Set a machine up as a fleet agent over SSH, in one go: make it a join code, then run the
    /// fleet's setup script there (the one `pooltime server add-machine` prints a one-liner
    /// for): it installs pooltime and Claude Code, joins, configures the agent and clones its
    /// repos, installs its service and lists what is left to do at the console. Safe to run
    /// again: the script checks before each step.
    Onboard(OnboardArgs),
}

#[derive(Debug, Args)]
pub struct OnboardArgs {
    /// `[user@]host` to reach the machine with your ssh (keys or agent, no password); it is also
    /// its ssh target, which views use only while the machine runs an older pooltime.
    pub target: String,
    /// The machine's name in the fleet (default: TARGET's host up to the first dot).
    #[arg(long)]
    pub name: Option<String>,
    /// Placement role (skipped, with a note, while the machine's pooltime lacks it).
    #[arg(long, value_parser = ["heavy", "light"])]
    pub role: Option<String>,
    /// Sessions the machine takes at once (skipped, with a note, while its pooltime lacks it).
    #[arg(long, value_name = "N")]
    pub capacity: Option<u32>,
    /// A repo to clone into ~/git/NAME and offer (repeatable; replaces the agent's repo list).
    #[arg(long = "repo", value_name = "NAME=GIT_URL", value_parser = setup::parse_repo)]
    pub repos: Vec<setup::RepoSpec>,
    /// The Claude Code profile (settings dir) the agent serves. A folder in your home here
    /// means the same folder in the machine's home (`~/.claude-personal` stays
    /// `~/.claude-personal`). Default: the one this shell uses (`CLAUDE_CONFIG_DIR`), else
    /// ~/.claude-personal: the same profile id groups the machine's sessions with the fleet's.
    #[arg(long, value_name = "DIR")]
    pub profile: Option<String>,
    /// Run the agent in the user's login session (for iOS simulators and Android emulators)
    /// instead of as a headless daemon; needs automatic login to survive a restart.
    #[arg(long)]
    pub gui: bool,
    /// Leave config sync off (by default every machine but a `light` one syncs the fleet's
    /// Claude settings, memory and MCP servers through the fleet server).
    #[arg(long)]
    pub no_share: bool,
    /// Leave secrets delivery off (by default every machine but a `light` one gets the fleet
    /// server's secrets in the profile it serves).
    #[arg(long)]
    pub no_secrets: bool,
    /// Check, and print the setup script that would run (without its join code); change
    /// nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// The fleet server URL the machine reaches (default: the server's join URL, or under
    /// system trust this view's).
    #[arg(long, value_name = "URL")]
    pub server_url: Option<String>,
}

/// The machine name `target` suggests: its host, up to the first dot (an IP address whole).
pub fn default_name(target: &str) -> String {
    let host = target.rsplit_once('@').map_or(target, |(_, h)| h);
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_owned();
    }
    host.split('.').next().unwrap_or(host).to_owned()
}

/// The profile folder the machine's agent serves: `--profile` if given, else this shell's
/// `CLAUDE_CONFIG_DIR` (unset or empty: none, so the setup script's default), as the same path
/// in the machine's home when it is in this one ([`onboard::remote_profile`]).
pub fn profile_for(
    flag: Option<&str>,
    env: Option<&str>,
    home: &std::path::Path,
) -> Option<String> {
    flag.or(env.filter(|d| !d.is_empty()))
        .map(|d| onboard::remote_profile(d, home))
}

/// The fleet server through this view's token.
struct ViewApi {
    client: Client,
    view: String,
    url: Option<String>,
    system: bool,
}

impl ViewApi {
    /// Say what a refusal means for onboarding.
    fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        let Some(r) = refused(&e) else { return e };
        let view = &self.view;
        match r.status.as_u16() {
            401 => anyhow::anyhow!(
                "the fleet server doesn't know this view's token (revoked?): join again with `pooltime view join CODE`"
            ),
            403 => anyhow::anyhow!(
                "this view ({view}) isn't an admin of the fleet server: there, `pooltime server promote {view}` (or join with `pooltime server add-view NAME --admin`)"
            ),
            404 => anyhow::anyhow!(
                "the fleet server is too old to make join codes for onboarding: update pooltime there"
            ),
            _ => anyhow::anyhow!("the fleet server refused: {}", r.message),
        }
    }
}

impl FleetApi for ViewApi {
    async fn check(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<String> {
        self.client
            .machine_join_code(name, true, self.url.as_deref(), self.system, opts)
            .await
            .map(|a| a.url)
            .map_err(|e| self.explain(e))
    }

    async fn setup_script(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<SetupScript> {
        let answer = self
            .client
            .machine_join_code(name, false, self.url.as_deref(), self.system, opts)
            .await
            .map_err(|e| self.explain(e))?;
        let path = answer.script_path.ok_or_else(|| {
            anyhow::anyhow!("the fleet server makes no setup scripts: update pooltime there")
        })?;
        Ok(SetupScript(self.client.setup_script(&path).await?))
    }

    async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>> {
        Ok(self.client.snapshot().await?.machines)
    }
}

pub async fn run(paths: &Paths, cmd: FleetCmd) -> anyhow::Result<i32> {
    match cmd {
        FleetCmd::Onboard(args) => {
            let cfg = ViewConfig::load(&paths.fleet_dir())?;
            let system = cfg.trust == Trust::System;
            // Under system trust the server can't pin itself: the machine reaches the URL this
            // view does, unless told otherwise.
            let url = args
                .server_url
                .clone()
                .or_else(|| system.then(|| cfg.server.clone()));
            let api = ViewApi {
                client: Client::new(&cfg)?,
                view: cfg.name.clone(),
                url,
                system,
            };
            let home = crate::config::home_dir().unwrap_or_default();
            let env_profile = std::env::var("CLAUDE_CONFIG_DIR").ok();
            let profile = profile_for(args.profile.as_deref(), env_profile.as_deref(), &home);
            let plan = Plan {
                name: args.name.unwrap_or_else(|| default_name(&args.target)),
                opts: SetupOptions {
                    role: args.role,
                    capacity: args.capacity,
                    repos: args.repos,
                    profile,
                    gui: args.gui,
                    ssh: Some(args.target.clone()),
                    no_share: args.no_share,
                    no_secrets: args.no_secrets,
                },
                target: args.target,
                dry_run: args.dry_run,
                verify_wait: Duration::from_secs(120),
                verify_every: Duration::from_secs(3),
            };
            plan.validate()?;
            let from = if args.profile.is_some() {
                ""
            } else if plan.opts.profile.is_some() {
                " (this shell's CLAUDE_CONFIG_DIR)"
            } else {
                " (the fleet's default)"
            };
            println!(
                "onboarding {} as {}, profile {}{from}; the setup {}",
                plan.target,
                plan.name,
                plan.opts.profile(),
                plan.opts.sync_summary()
            );
            let mut remote = Ssh::new(&plan.target)?;
            let outcome = onboard::onboard(&plan, &mut remote, &api, &mut |line| {
                println!("{line}");
            })
            .await?;
            Ok(match outcome {
                Outcome::Done => {
                    if !plan.dry_run {
                        println!("\n{} is onboarded.", plan.name);
                    }
                    0
                }
                Outcome::Stopped => {
                    println!("\nstopped: do what the ! says, then run the same command again; it carries on from there.");
                    1
                }
            })
        }
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn the_profile_defaults_to_this_shells_at_the_same_place_in_the_machines_home() {
        let home = std::path::Path::new("/Users/laptop-user");
        // Unset (or empty): none, so the machine's `~/.claude`, like here.
        assert_eq!(profile_for(None, None, home), None);
        assert_eq!(profile_for(None, Some(""), home), None);
        // This shell's profile, moved into the machine's home.
        assert_eq!(
            profile_for(None, Some("/Users/laptop-user/.claude-personal"), home).as_deref(),
            Some("~/.claude-personal")
        );
        // `--profile ~/.claude-personal`, which the shell expanded here, wins.
        assert_eq!(
            profile_for(
                Some("/Users/laptop-user/.claude-personal/"),
                Some("/Users/laptop-user/.claude-work"),
                home
            )
            .as_deref(),
            Some("~/.claude-personal")
        );
        // Already in `~` form, or outside this home: as given.
        assert_eq!(
            profile_for(Some("~/.claude-personal"), None, home).as_deref(),
            Some("~/.claude-personal")
        );
        assert_eq!(
            profile_for(Some("/opt/claude-fleet"), None, home).as_deref(),
            Some("/opt/claude-fleet")
        );
        // A folder merely starting with the home's name is not in it.
        assert_eq!(
            profile_for(Some("/Users/laptop-user2/.claude-x"), None, home).as_deref(),
            Some("/Users/laptop-user2/.claude-x")
        );
        // Its id is what groups sessions across machines.
        assert_eq!(onboard::profile_id("~/.claude-personal"), "claude-personal");
        assert_eq!(onboard::profile_id("~/.claude"), "default");
    }

    #[test]
    fn the_default_name_is_the_short_host() {
        assert_eq!(default_name("me@mini-1.example.lan"), "mini-1");
        assert_eq!(default_name("mini-2"), "mini-2");
        assert_eq!(default_name("me@10.0.0.5"), "10.0.0.5");
    }
}
