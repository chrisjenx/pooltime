//! `pooltime assistant`: the session list, opened on the way to an assistant for this folder's repository.

use std::io::IsTerminal;

use clap::Args;

use crate::config::Paths;
use crate::fleet::view;
use crate::fleet::view::client::{Client, ViewConfig};

#[derive(Debug, Args)]
pub struct AssistantArgs {
    /// The Claude Code profile it runs in (`claude-work`, `default`); by default as `pooltime view`.
    #[arg(long, value_name = "ID")]
    pub profile: Option<String>,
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
    if !ViewConfig::path(&dir).exists() {
        println!("{OFF}");
        return Ok(1);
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
