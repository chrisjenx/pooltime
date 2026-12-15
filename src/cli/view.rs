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
    /// POC: show every profile's sessions, not just `CLAUDE_CONFIG_DIR`'s.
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
    if args.json {
        let mut snap = Client::new(&cfg)?.snapshot().await?;
        if !args.all_profiles {
            // POC: the profile this shell is in (direnv sets CLAUDE_CONFIG_DIR per folder).
            let want = crate::fleet::claude::profile_label(
                &crate::fleet::claude::resolve_config_dir(None, |k| std::env::var(k).ok()),
            );
            // Sessions from older agents carry no profile: kept, as their profile is unknown.
            snap.sessions
                .retain(|s| s.info.profile.as_deref().is_none_or(|p| p == want));
            eprintln!("profile: {want} ({} sessions)", snap.sessions.len());
        }
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(0);
    }
    view::run(cfg, &dir, paths).await?;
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
