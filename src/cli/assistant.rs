//! `pooltime assistant`: the session list, opened on the way to an assistant for this folder's repository.
//! Somebody who has only the pool is asked first whether to turn that list on ([`super::alone`]).

use std::io::IsTerminal;

use clap::Args;

use super::alone::{self, Next};
use crate::config::Paths;
use crate::fleet::view;
use crate::fleet::view::client::{Client, ViewConfig};

#[derive(Debug, Args)]
pub struct AssistantArgs {
    /// The Claude Code profile it runs in (`claude-work`, `default`); by default as `pooltime view`.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
    /// Other ports than 3470 and 3466 for the session list, when this turns it on.
    #[arg(long, hide = true, value_name = "SERVER,RELAY")]
    pub ports: Option<alone::Ports>,
    /// As of `pooltime view`.
    #[arg(long, hide = true)]
    pub start_check: bool,
}

const OFF: &str = "\
An assistant works through pooltime's session list, and that is off here.

It also needs a second Mac that stays on: the assistant runs there, so that
it goes on while the one you work at sleeps.

How to set both up:
  https://github.com/chrisjenx/pooltime/blob/main/docs/fleet.md#setup";

const NO_TERMINAL: &str = "pooltime assistant opens a screen, and this isn't a terminal.";

pub async fn run(paths: &Paths, args: AssistantArgs) -> anyhow::Result<i32> {
    let dir = paths.fleet_dir();
    if args.start_check {
        return view::upgrade::start_check(|| Client::new(&ViewConfig::load(&dir)?).map(drop));
    }
    let here = std::env::current_dir()?;
    match alone::offer(paths, &here, args.ports).await? {
        Next::Open { now: true } => alone::say_on(alone::repo_name(&here).as_deref()),
        Next::Open { now: false } => {}
        Next::NotHere => {
            println!("{OFF}");
            return Ok(1);
        }
        Next::Over(code) => return Ok(code),
    }
    if !std::io::stdin().is_terminal() || !std::io::stdout().is_terminal() {
        eprintln!("{NO_TERMINAL}");
        return Ok(1);
    }
    let before = view::upgrade::take(&dir);
    let _screen = view::upgrade::GiveBack;
    let cfg = ViewConfig::load(&dir)?;
    let home = crate::config::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR");
    let profile = view::Profile::new(env_dir.as_deref(), args.profile.as_deref(), false, &home);
    view::run(cfg, &dir, paths, profile, before, true).await?;
    Ok(0)
}
