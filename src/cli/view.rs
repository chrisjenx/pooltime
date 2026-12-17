//! `pooltime view`: the fleet's sessions on this terminal.

use clap::{Args, Subcommand};

use crate::config::{Care, Level, Paths};
use crate::fleet::view;
use crate::fleet::view::assistant::{self, Target};
use crate::fleet::view::client::{Client, Field, ViewConfig};

#[derive(Debug, Args)]
pub struct ViewArgs {
    #[command(subcommand)]
    pub cmd: Option<ViewCmd>,
    /// Print the fleet snapshot as JSON and exit.
    #[arg(long)]
    pub json: bool,
    /// Show one Claude Code profile (`claude-work`, `default`); by default the view follows
    /// `CLAUDE_CONFIG_DIR`, and shows every profile when it is unset.
    #[arg(
        long,
        value_name = "ID",
        conflicts_with = "all_profiles",
        global = true
    )]
    pub profile: Option<String>,
    /// Show every profile, whatever `CLAUDE_CONFIG_DIR` says.
    #[arg(long, global = true)]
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
    /// What the fleet server's assistant holds for you, its levels, and the pause. Prints Needs
    /// you, To check and Projects, then exits.
    Assistant(AssistantCmd),
}

#[derive(Debug, Args)]
pub struct AssistantCmd {
    #[command(subcommand)]
    pub cmd: Option<AssistantSub>,
    /// Print what the server answered, as JSON (`{"overview": …, "projects": …}`).
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Subcommand)]
pub enum AssistantSub {
    /// Set the level (and care) of a project or a session.
    Level {
        /// A project (`owner/repo`, or one the assistant lists) or a session id.
        target: String,
        /// off, watch, shadow, safe, autopilot, or `default` to clear it.
        #[arg(value_parser = level_arg)]
        level: Field<Level>,
        /// strict, normal, relaxed, or `default` to clear it; left alone when not given.
        #[arg(long, value_parser = care_arg)]
        care: Option<Field<Care>>,
    },
    /// Pause the assistant: every level is capped at shadow, so nothing is sent.
    Pause,
    /// Resume after a pause.
    Resume,
}

fn level_arg(s: &str) -> Result<Field<Level>, String> {
    if s == "default" {
        return Ok(Field::Clear);
    }
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map(Field::Set)
        .map_err(|_| {
            format!("unknown level {s:?}: use off, watch, shadow, safe, autopilot or default")
        })
}

fn care_arg(s: &str) -> Result<Field<Care>, String> {
    if s == "default" {
        return Ok(Field::Clear);
    }
    serde_json::from_value(serde_json::Value::String(s.to_owned()))
        .map(Field::Set)
        .map_err(|_| format!("unknown care {s:?}: use strict, normal, relaxed or default"))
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
    if let Some(ViewCmd::Assistant(cmd)) = args.cmd {
        return run_assistant(&Client::new(&cfg)?, profile.filter.id(), cmd).await;
    }
    if args.json {
        let snap = Client::new(&cfg)?.snapshot().await?;
        let snap = view::model::filter_snapshot(snap, &profile.filter);
        println!("{}", serde_json::to_string_pretty(&snap)?);
        return Ok(0);
    }
    view::run(cfg, &dir, paths, profile).await?;
    Ok(0)
}

/// `pooltime view assistant …`. `profile` is the profile the view is scoped to (`--profile`, or
/// the one `CLAUDE_CONFIG_DIR` names): the routes are asked for it alone.
async fn run_assistant(
    client: &Client,
    profile: Option<&str>,
    cmd: AssistantCmd,
) -> anyhow::Result<i32> {
    // An older server (or one with the assistant off) has none of its routes: say so, not 404.
    if let Some(why) = no_assistant(&client.snapshot().await?) {
        anyhow::bail!(why);
    }
    match cmd.cmd {
        None => {
            let overview = client.assistant_overview(None, profile).await?;
            let projects = client.assistant_projects(profile).await?;
            if cmd.json {
                let both = serde_json::json!({ "overview": overview, "projects": projects });
                println!("{}", serde_json::to_string_pretty(&both)?);
            } else {
                let overview: assistant::Overview = serde_json::from_value(overview)?;
                let projects: Vec<assistant::ProjectRow> = serde_json::from_value(projects)?;
                print!(
                    "{}",
                    assistant::report(&overview, &projects, crate::util::now_ms())
                );
            }
        }
        Some(AssistantSub::Pause) => {
            client.assistant_pause(true).await?;
            println!("paused: nothing is sent");
        }
        Some(AssistantSub::Resume) => {
            client.assistant_pause(false).await?;
            println!("resumed");
        }
        Some(AssistantSub::Level {
            target,
            level,
            care,
        }) => {
            let projects: Vec<assistant::ProjectRow> =
                serde_json::from_value(client.assistant_projects(profile).await?)?;
            let snap = client.snapshot().await?;
            let scope = match assistant::resolve_target(&target, &projects, &snap, profile)
                .map_err(|e| anyhow::anyhow!(e))?
            {
                // The server reads a missing profile as `default`.
                Target::Project { profile, project } => assistant::Scope::Project {
                    profile: profile.unwrap_or_else(|| "default".into()),
                    project,
                },
                Target::Session(id) => assistant::Scope::Session(id),
            };
            let set = client
                .assistant_set(&scope, level, care.unwrap_or(Field::Keep))
                .await?;
            println!("{}", assistant::setting_words(&target, &set));
        }
    }
    Ok(0)
}

/// Why `pooltime view assistant` can do nothing on a server, if it can't: the server does not
/// say it runs the assistant.
fn no_assistant(snap: &crate::fleet::proto::Snapshot) -> Option<&'static str> {
    let on = snap
        .server_capabilities
        .iter()
        .any(|c| c == crate::fleet::proto::server_capability::ASSISTANT);
    (!on).then_some(
        "the fleet server has no assistant: it is off there (`[fleet.assistant] enabled = true` \
         in the server's config) or the server's pooltime is older than this one",
    )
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

#[cfg(test)]
mod tests {
    use super::*;
    use clap::Parser;

    #[derive(Parser)]
    struct Cli {
        #[command(flatten)]
        view: ViewArgs,
    }

    fn assistant(args: &[&str]) -> AssistantCmd {
        let mut argv = vec!["pooltime", "assistant"];
        argv.extend_from_slice(args);
        match Cli::try_parse_from(argv).unwrap().view.cmd {
            Some(ViewCmd::Assistant(a)) => a,
            other => panic!("not the assistant: {other:?}"),
        }
    }

    #[test]
    fn cli_level_parses_default_as_clear() {
        let AssistantSub::Level {
            target,
            level,
            care,
        } = assistant(&["level", "shop-app", "default"]).cmd.unwrap()
        else {
            panic!("level")
        };
        assert_eq!(target, "shop-app");
        assert_eq!(level, Field::Clear);
        assert_eq!(care, None, "care is left alone unless asked for");

        let AssistantSub::Level { level, care, .. } =
            assistant(&["level", "me/homelab", "safe", "--care", "default"])
                .cmd
                .unwrap()
        else {
            panic!("level")
        };
        assert_eq!(level, Field::Set(Level::Safe));
        assert_eq!(care, Some(Field::Clear));

        let AssistantSub::Level { level, care, .. } =
            assistant(&["level", "abc", "autopilot", "--care", "strict"])
                .cmd
                .unwrap()
        else {
            panic!("level")
        };
        assert_eq!(
            (level, care),
            (Field::Set(Level::Autopilot), Some(Field::Set(Care::Strict)))
        );
    }

    #[test]
    fn cli_rejects_unknown_levels_and_cares_and_knows_pause_resume_and_json() {
        let err = Cli::try_parse_from(["pooltime", "assistant", "level", "x", "sometimes"])
            .err()
            .unwrap()
            .to_string();
        assert!(
            err.contains("off, watch, shadow, safe, autopilot or default"),
            "{err}"
        );
        let err = Cli::try_parse_from([
            "pooltime",
            "assistant",
            "level",
            "x",
            "safe",
            "--care",
            "wild",
        ])
        .err()
        .unwrap()
        .to_string();
        assert!(err.contains("strict, normal, relaxed or default"), "{err}");
        assert!(matches!(
            assistant(&["pause"]).cmd,
            Some(AssistantSub::Pause)
        ));
        assert!(matches!(
            assistant(&["resume"]).cmd,
            Some(AssistantSub::Resume)
        ));
        let plain = assistant(&[]);
        assert!(plain.cmd.is_none() && !plain.json);
        assert!(assistant(&["--json"]).json);
    }

    #[test]
    fn profile_may_come_before_or_after_assistant() {
        for argv in [
            &[
                "pooltime",
                "--profile",
                "claude-work",
                "assistant",
                "level",
                "x",
                "safe",
            ][..],
            &[
                "pooltime",
                "assistant",
                "--profile",
                "claude-work",
                "level",
                "x",
                "safe",
            ],
            &[
                "pooltime",
                "assistant",
                "level",
                "x",
                "safe",
                "--profile",
                "claude-work",
            ],
        ] {
            let v = Cli::try_parse_from(argv).unwrap().view;
            assert_eq!(v.profile.as_deref(), Some("claude-work"), "{argv:?}");
            assert!(matches!(v.cmd, Some(ViewCmd::Assistant(_))), "{argv:?}");
        }
        let v = Cli::try_parse_from(["pooltime", "assistant", "--all-profiles"])
            .unwrap()
            .view;
        assert!(v.all_profiles);
        assert!(
            Cli::try_parse_from(["pooltime", "assistant", "--all-profiles", "--profile", "x"])
                .is_err()
        );
    }

    #[test]
    fn an_older_server_is_said_to_have_no_assistant() {
        let mut snap = crate::fleet::proto::Snapshot::default();
        assert!(no_assistant(&snap).is_some_and(|m| m.contains("no assistant")));
        snap.server_capabilities = vec!["assistant".into()];
        assert_eq!(no_assistant(&snap), None);
    }
}
