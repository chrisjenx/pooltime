//! `pooltime view`: the fleet's sessions on this terminal.

use clap::{Args, Subcommand};

use crate::config::Paths;
use crate::fleet::view;
use crate::fleet::view::client::{Client, ViewConfig};

#[derive(Debug, Args)]
pub struct ViewArgs {
    #[command(subcommand)]
    pub cmd: Option<ViewCmd>,
    /// Print the fleet snapshot as JSON and exit.
    #[arg(long)]
    pub json: bool,
    /// Show one Claude Code profile (`claude-work`, `default`); by default the view follows
    /// `CLAUDE_CONFIG_DIR`, and shows every profile when it is unset.
    #[arg(long, value_name = "ID", conflicts_with = "all_profiles")]
    pub profile: Option<String>,
    /// Show every profile, whatever `CLAUDE_CONFIG_DIR` says.
    #[arg(long)]
    pub all_profiles: bool,
}

#[derive(Debug, Subcommand)]
pub enum ViewCmd {
    /// Join a fleet server with a code from `pooltime server add-view`.
    Join { code: String },
    /// The status of the pool the fleet server runs in (admin token).
    Status {
        #[arg(long)]
        json: bool,
    },
    /// Sign an account of the fleet server's pool in from here (admin token): open the URL in
    /// any browser and paste the code it shows. Creates the account when new.
    Login {
        name: String,
        /// Email to pre-fill on the sign-in page.
        #[arg(long)]
        email: Option<String>,
        #[command(flatten)]
        signin: crate::cli::accounts::SignInFlags,
    },
}

pub async fn run(paths: &Paths, args: ViewArgs) -> anyhow::Result<i32> {
    let dir = paths.fleet_dir();
    if let Some(ViewCmd::Join { code }) = args.cmd {
        let cfg = view::join(&dir, &code).await?;
        println!("joined {} as {}", cfg.server, cfg.name);
        println!("next: pooltime view");
        return Ok(0);
    }
    let cfg = ViewConfig::load(&dir)?;
    match args.cmd {
        Some(ViewCmd::Status { json }) => {
            return crate::cli::status::run(&pool_client(&cfg)?, json).await;
        }
        Some(ViewCmd::Login {
            name,
            email,
            mut signin,
        }) => {
            // The pool's callback listener is on the server, not here.
            signin.mode = Some(crate::cli::accounts::Mode::Paste);
            let c = pool_client(&cfg)?;
            let saved =
                crate::cli::accounts::login(paths, Some(&c), &name, email.as_deref(), &signin)
                    .await?;
            return Ok(if saved { 0 } else { 1 });
        }
        _ => {}
    }
    let home = crate::config::home_dir().unwrap_or_else(|| std::path::PathBuf::from("."));
    let env_dir = std::env::var_os("CLAUDE_CONFIG_DIR");
    let profile = view::Profile::new(
        env_dir.as_deref(),
        args.profile.as_deref(),
        args.all_profiles,
        &home,
    );
    if args.json {
        let snap = Client::new(&cfg)?.snapshot().await?;
        let snap = view::model::filter_snapshot(snap, &profile.filter);
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(0);
    }
    view::run(cfg, &dir, paths, profile).await?;
    Ok(0)
}

/// The management API of the server's pool, reached with this view's token.
fn pool_client(cfg: &ViewConfig) -> anyhow::Result<crate::cli::client::Client> {
    let http = crate::fleet::tls::client_for(cfg.trust, &cfg.cert)?;
    Ok(crate::cli::client::Client::via_fleet(
        &cfg.server,
        http,
        cfg.token.clone(),
    ))
}
