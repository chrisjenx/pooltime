//! `pooltime server`: run the fleet server and manage who may join it. The management commands
//! work directly on `fleet.db` and the certificate, so they need no running server.

use std::net::{IpAddr, Ipv4Addr};

use anyhow::Context;
use clap::{Args, Subcommand};

use crate::config::{FleetCfg, Paths};
use crate::fleet::server::auth::{CodeTrust, FleetAuth, Role, JOIN_TTL};
use crate::fleet::server::Hosted;
use crate::fleet::service;
use crate::fleet::tls;

const DEFAULT_PORT: u16 = 3470;

#[derive(Debug, Subcommand)]
pub enum ServerCmd {
    /// Run the fleet server in the foreground.
    Run(RunArgs),
    /// Print a join code for a machine (an agent).
    AddMachine {
        name: String,
        #[command(flatten)]
        target: Target,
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
    /// Send a test push notification to every device VIEW registered (`[fleet.push]`).
    PushTest { view: String },
    /// Run the server as a background service (launchd or systemd) that starts at login.
    #[command(subcommand)]
    Service(ServiceCmd),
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
    /// (needs --url) for a server behind a reverse proxy with a publicly trusted certificate:
    /// the system's certificate authorities and the URL's host name.
    #[arg(long, value_enum, default_value_t = TrustArg::Pinned)]
    pub trust: TrustArg,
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
        ServerCmd::AddMachine { name, target } => {
            add(paths, Role::Machine, &name, &target, false)?;
            Ok(0)
        }
        ServerCmd::AddView {
            name,
            admin,
            qr,
            target,
        } => {
            let role = if admin { Role::Admin } else { Role::View };
            add(paths, role, &name, &target, qr)?;
            Ok(0)
        }
        ServerCmd::Revoke { name, role } => {
            let revoked = open_auth(&dir)?.revoke_roles(&name, role)?;
            if revoked.is_empty() {
                match role {
                    Some(r) => eprintln!("no active {} token named {name}", r.as_str()),
                    None => eprintln!("no active token named {name}"),
                }
                return Ok(1);
            }
            let roles: Vec<&str> = revoked.iter().map(|r| r.as_str()).collect();
            println!("revoked {name} ({})", roles.join(", "));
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
        ServerCmd::Tokens { all } => {
            let auth = open_auth(&dir)?;
            let tokens = auth.list()?;
            for line in token_lines(&tokens, all) {
                println!("{line}");
            }
            for c in auth.pending_codes()? {
                println!("{:<24} {:<8} join code pending", c.name, c.role.as_str());
            }
            Ok(0)
        }
    }
}

/// `server tokens` lines: live tokens, and revoked ones only with `all` (else a count of them).
fn token_lines(tokens: &[crate::fleet::server::auth::TokenRow], all: bool) -> Vec<String> {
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
        lines.push(format!("{:<24} {:<8} {state}", t.name, t.role.as_str()));
    }
    if hidden > 0 {
        lines.push(format!("({hidden} revoked not shown: --all lists them)"));
    }
    lines
}

fn open_auth(dir: &std::path::Path) -> anyhow::Result<FleetAuth> {
    FleetAuth::open(&dir.join("fleet.db"))
}

fn add(paths: &Paths, role: Role, name: &str, target: &Target, qr: bool) -> anyhow::Result<()> {
    let dir = paths.fleet_dir();
    if target.trust == TrustArg::System {
        let Some(url) = &target.url else {
            anyhow::bail!("--trust system needs --url: the public https URL the proxy serves (e.g. https://fleet.example.com)");
        };
        check_system_url(url)?;
    }
    let material = tls::load_or_create(&dir.join("tls"), None)?;
    let url = match &target.url {
        Some(u) => u.clone(),
        None => {
            let host = advertised_hosts(&dir).into_iter().next();
            let port = target
                .port
                .or_else(|| Hosted::last_port(&dir))
                .unwrap_or(DEFAULT_PORT);
            join_url(host.as_deref().unwrap_or("127.0.0.1"), port)
        }
    };
    let trust = match target.trust {
        TrustArg::Pinned => CodeTrust::Pinned(&material.fingerprint),
        TrustArg::System => CodeTrust::System,
    };
    let code = open_auth(&dir)?.create_join_code(role, name, JOIN_TTL, &url, trust)?;
    println!("{code}");
    // stdout keeps only the code, so `$(pooltime server add-view …)` still captures it.
    if qr {
        eprintln!("\n{}", qr_text(&code)?);
    }
    eprintln!("valid for 10 minutes, single use");
    Ok(())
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

/// A system-trust URL must be https with a host name: public certificate authorities don't
/// certify bare IPs in practice, and host name verification is the whole check.
fn check_system_url(url: &str) -> anyhow::Result<()> {
    let u = reqwest::Url::parse(url).with_context(|| format!("invalid --url {url:?}"))?;
    if u.scheme() != "https" {
        anyhow::bail!("--trust system needs an https:// URL");
    }
    if u.host_str().is_none() {
        anyhow::bail!("--url has no host");
    }
    if u.domain().is_none() {
        anyhow::bail!(
            "--trust system needs a host name in --url, not an IP address (use the default pinned trust for an IP)"
        );
    }
    Ok(())
}

/// `https://host:port`, bracketing a bare IPv6 address.
fn join_url(host: &str, port: u16) -> String {
    if host.parse::<std::net::Ipv6Addr>().is_ok() {
        format!("https://[{host}]:{port}")
    } else {
        format!("https://{host}:{port}")
    }
}

/// The persisted `--advertise` list, in the order given on the command line.
fn advertised_hosts(dir: &std::path::Path) -> Vec<String> {
    std::fs::read(dir.join("tls").join("advertise.json"))
        .ok()
        .and_then(|b| serde_json::from_slice(&b).ok())
        .unwrap_or_default()
}

/// `[fleet.push]` from `config.toml`; a broken config only turns pushes off.
/// The config file's `[fleet]`, for its push and assistant sections. An unreadable file turns
/// both off rather than failing the server.
fn file_fleet_cfg(paths: &Paths) -> FleetCfg {
    match crate::config::Config::load_file(paths) {
        Ok(c) => c.fleet,
        Err(e) => {
            tracing::warn!(error = %format!("{e:#}"), "config unreadable; fleet push notifications and the assistant are off");
            Default::default()
        }
    }
}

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
    let hosted = Hosted::open(
        &paths.fleet_dir(),
        &FleetCfg {
            enabled: true,
            bind: args.bind,
            port: args.port,
            advertise: args.advertise,
            inference_url: None,
            push: file.push,
            assistant: file.assistant,
            weights: file.weights,
        },
    )?
    .with_config(paths);
    let addr = hosted.addr;
    let listener = tokio::net::TcpListener::bind(addr)
        .await
        .with_context(|| format!("bind {addr}"))?;
    println!("fleet server on https://{addr}");
    println!("certificate fingerprint {}", hosted.fingerprint);
    tokio::select! {
        r = hosted.serve_on(listener) => {
            r.context("fleet server stopped")?;
        }
        _ = tokio::signal::ctrl_c() => {}
    }
    Ok(0)
}

#[cfg(test)]
mod tests {
    use super::*;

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
        let lines = token_lines(&tokens, false);
        assert_eq!(lines.len(), 2, "{lines:?}");
        assert!(lines[0].starts_with("mini-1") && lines[0].ends_with("active"));
        assert_eq!(lines[1], "(2 revoked not shown: --all lists them)");
        let all = token_lines(&tokens, true);
        assert_eq!(all.len(), 3);
        assert!(all[2].starts_with("older") && all[2].ends_with("revoked"));
    }

    #[test]
    fn join_url_brackets_ipv6_only() {
        assert_eq!(join_url("mini.local", 3470), "https://mini.local:3470");
        assert_eq!(join_url("10.0.0.5", 4000), "https://10.0.0.5:4000");
        assert_eq!(join_url("fd00::5", 3470), "https://[fd00::5]:3470");
        assert_eq!(join_url("[fd00::5]", 3470), "https://[fd00::5]:3470");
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
