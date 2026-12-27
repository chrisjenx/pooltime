//! Managing a pool from another machine ([`crate::remote_admin`]):
//!
//! - on the pool's machine, `pooltime remote-admin enable|disable|status|key`;
//! - on the machine to manage from, `pooltime pool use-remote URL --key-file PATH`,
//!   `pool forget-remote` and `pool show`.
//!
//! The key is never printed to a terminal: `remote-admin key` writes it only to a pipe, and
//! `use-remote` reads it from a file or standard input.

use std::io::IsTerminal;
use std::path::PathBuf;

use anyhow::{bail, Context};
use clap::Subcommand;

use super::client::{self, Client};
use super::doctor::{Check, Level};
use crate::claude_code::remote;
use crate::config::{Config, Paths};
use crate::remote_admin::{self, ClientCfg, Enabled};

#[derive(Debug, Subcommand)]
pub enum RemoteAdminCmd {
    /// Let `pooltime` on other machines manage this pool with a remote admin key (full admin).
    /// Keeps the existing key unless --rotate.
    Enable {
        /// Who may present the key (repeatable or comma-separated): `private` (LAN ranges),
        /// `tailnet` (100.64.0.0/10), an address, a network (192.168.1.0/24), or `any`. Loopback
        /// is always allowed. Default: the current list, or private,tailnet.
        #[arg(long = "allow-from", value_name = "RULE", value_delimiter = ',')]
        allow_from: Vec<String>,
        /// Make a new key (every machine set up with the old one must be set up again).
        #[arg(long)]
        rotate: bool,
    },
    /// Stop accepting the remote admin key (deletes it).
    Disable,
    /// Whether remote admin is on, and who may use it.
    Status,
    /// Write the key to standard output, for a pipe only (refused on a terminal). Prefer
    /// `pooltime pool use-remote URL --ssh HOST` on the managing machine, which runs this over
    /// SSH and never shows the key; over a plain `ssh` its output reaches your terminal unless
    /// piped straight into `pool use-remote --key-file -`.
    Key,
}

#[derive(Debug, Subcommand)]
pub enum PoolCmd {
    /// Manage the pool on another machine from this one: management commands (status, accounts,
    /// unlock, open, ...) go there whenever no pool here takes this machine's key.
    UseRemote {
        /// The pool's root URL (http://pool-host:3460).
        url: String,
        /// Fetch its remote admin key over SSH from this host (runs `pooltime remote-admin key`
        /// there; the key never reaches the screen).
        #[arg(long, value_name = "HOST", required_unless_present = "key_file")]
        ssh: Option<String>,
        /// With --ssh: the pooltime command on that host (when a non-interactive SSH session
        /// does not have it on PATH).
        #[arg(
            long,
            value_name = "PATH",
            requires = "ssh",
            default_value = "pooltime"
        )]
        remote_bin: String,
        /// Read its remote admin key from the first line of this file (`-`: standard input).
        #[arg(long, value_name = "PATH", conflicts_with = "ssh")]
        key_file: Option<PathBuf>,
        /// Save it even if the pool does not answer or refuses the key.
        #[arg(long)]
        no_check: bool,
    },
    /// Stop managing a pool on another machine from here (deletes the saved key).
    ForgetRemote,
    /// Which pool management commands act on.
    Show,
}

pub async fn run_admin(paths: &Paths, cmd: RemoteAdminCmd) -> anyhow::Result<i32> {
    match cmd {
        RemoteAdminCmd::Enable { allow_from, rotate } => {
            let given = (!allow_from.is_empty()).then_some(allow_from);
            let (cfg, how) = remote_admin::enable(paths, given, rotate)?;
            println!(
                "remote admin {} for {}, and loopback",
                match how {
                    Enabled::Created => "enabled (new key)",
                    Enabled::Kept => "enabled (key kept)",
                    Enabled::Rotated =>
                        "enabled with a NEW key (set up every managing machine again)",
                },
                remote_admin::describe_allow(&cfg.allow_from)
            );
            println!(
                "the key is FULL admin over this pool (accounts, sign-ins, weights, the dashboard): \
                 keep it on machines you trust; it is in {} (0600). Dashboard sessions opened with \
                 it end when it is rotated or remote admin is disabled",
                remote_admin::host_path(paths).display()
            );
            println!(
                "loopback is always trusted: anything on this machine that forwards connections \
                 to the pool (a reverse proxy, an SSH or fleet tunnel) lets its clients past \
                 --allow-from (they still need the key)"
            );
            if cfg
                .allow_from
                .iter()
                .any(|r| r.trim().eq_ignore_ascii_case("any"))
            {
                println!(
                    "WARNING: --allow-from any: the remote admin key, and this machine's own key \
                     and its 30-day dashboard cookie, now count from any internet address that \
                     reaches this pool; narrow it unless the pool is only on a network you trust"
                );
            }
            let pool = Config::load(paths).unwrap_or_default();
            if pool.host.is_loopback() {
                println!(
                    "note: this pool listens on {} only, so other machines reach it only through an \
                     SSH tunnel",
                    pool.host
                );
            }
            let host = crate::plugins::source::local::short_hostname().to_ascii_lowercase();
            println!(
                "on the machine to manage from, run:\n  {}",
                client::use_remote_cmd(&format!("http://{host}:{}", pool.port))
            );
            Ok(0)
        }
        RemoteAdminCmd::Disable => {
            if remote_admin::disable(paths)? {
                println!("remote admin disabled: the remote admin key no longer works");
            } else {
                println!("remote admin was not enabled");
            }
            Ok(0)
        }
        RemoteAdminCmd::Status => {
            match remote_admin::load_host(paths)? {
                Some(cfg) => println!(
                    "remote admin: on, for {} and loopback ({})",
                    remote_admin::describe_allow(&cfg.allow_from),
                    remote_admin::host_path(paths).display()
                ),
                None => println!(
                    "remote admin: off (`pooltime remote-admin enable` lets another machine manage \
                     this pool)"
                ),
            }
            Ok(0)
        }
        RemoteAdminCmd::Key => {
            if std::io::stdout().is_terminal() {
                bail!(
                    "not printing the remote admin key to a terminal; on the managing machine run \
                     `pooltime pool use-remote URL --ssh <this-host>` instead"
                );
            }
            let cfg = remote_admin::load_host(paths)?.context(
                "remote admin is off on this machine; run `pooltime remote-admin enable` first",
            )?;
            println!("{}", cfg.key);
            Ok(0)
        }
    }
}

pub async fn run_pool(paths: &Paths, cmd: PoolCmd) -> anyhow::Result<i32> {
    match cmd {
        PoolCmd::UseRemote {
            url,
            ssh,
            remote_bin,
            key_file,
            no_check,
        } => {
            let url = remote::normalize_url(&url)?;
            let key = match (&ssh, &key_file) {
                (Some(host), _) => key_over_ssh(host, &remote_bin).await?,
                (None, Some(path)) => remote::read_key_file(path)?,
                (None, None) => bail!("give --ssh HOST or --key-file PATH"),
            };
            if !remote_admin::is_valid_key(&key) {
                bail!(
                    "that is not a remote admin key (64 hex characters); on the pool's machine \
                     `pooltime remote-admin key` writes it"
                );
            }
            if !no_check {
                check_remote(&url, &key).await?;
            }
            remote_admin::save_client(
                paths,
                &ClientCfg {
                    url: url.clone(),
                    key,
                },
            )?;
            println!("this machine now manages the pool at {url}");
            println!(
                "management commands (`pooltime status`, `pooltime accounts ...`, `pooltime unlock`, \
                 `pooltime open`) go there whenever no pool here takes this machine's key"
            );
            Ok(0)
        }
        PoolCmd::ForgetRemote => {
            if remote_admin::forget_client(paths)? {
                println!("forgot the remote pool: management commands act on this machine only");
            } else {
                println!("no remote pool was set up");
            }
            Ok(0)
        }
        PoolCmd::Show => {
            match client::find_managed(paths).await {
                Ok(Some(c)) if c.is_remote() => {
                    println!("management commands act on the pool at {}", c.label())
                }
                Ok(Some(c)) => println!(
                    "management commands act on this machine's pool ({})",
                    c.label()
                ),
                Ok(None) => println!("{}", client::not_running_hint(paths)),
                Err(e) => println!("{e:#}"),
            }
            Ok(0)
        }
    }
}

/// `ssh HOST <bin> remote-admin key`, its output captured (never shown): the first line.
/// SSH's own prompts (host key, password) still reach the terminal through stderr and stdin.
async fn key_over_ssh(host: &str, bin: &str) -> anyhow::Result<String> {
    if host.starts_with('-') || host.chars().any(char::is_whitespace) {
        bail!("{host:?} is not an SSH host");
    }
    let out = tokio::process::Command::new("ssh")
        // No terminal on the far side: the key must come back as plain output.
        .arg("-T")
        .arg("--")
        .arg(host)
        .arg(format!("{bin} remote-admin key"))
        .stdin(std::process::Stdio::inherit())
        .stderr(std::process::Stdio::inherit())
        .stdout(std::process::Stdio::piped())
        .output()
        .await
        .context("running ssh")?;
    if !out.status.success() {
        bail!(
            "`ssh {host} {bin} remote-admin key` failed ({}): is remote admin enabled there \
             (`pooltime remote-admin enable`), and is pooltime on its PATH (else --remote-bin)?",
            out.status
        );
    }
    let text = String::from_utf8_lossy(&out.stdout);
    let key = text.lines().next().unwrap_or_default().trim().to_string();
    if key.is_empty() {
        bail!("`ssh {host} {bin} remote-admin key` printed no key");
    }
    Ok(key)
}

/// The pool at `url` answers as a pooltime and takes `key` as its remote admin key.
async fn check_remote(url: &str, key: &str) -> anyhow::Result<()> {
    let http = remote::http_client()?;
    let h = remote::probe_health(&http, url).await;
    match h.state {
        remote::HealthState::Ok | remote::HealthState::Draining => {}
        remote::HealthState::NotPooltime => {
            bail!("{url} answers, but not as a pooltime (pass --no-check to save it anyway)")
        }
        remote::HealthState::Unreachable(why) => {
            bail!("the pool at {url} is unreachable: {why} (pass --no-check to save it anyway)")
        }
    }
    Client::remote(url, key.to_string())?
        .check_manage()
        .await
        .context("not saved (pass --no-check to save it anyway)")
}

/// `doctor`'s line about managing a pool on another machine: whether the one set up with
/// `pool use-remote` takes this machine's key. Nothing when none is set up.
pub async fn doctor_checks(paths: &Paths) -> Vec<Check> {
    let mut out = Vec::new();
    if let Ok(Some(cfg)) = remote_admin::load_host(paths) {
        out.push(Check::new(
            Level::Info,
            "remote admin",
            format!(
                "on, for {} and loopback (full admin)",
                remote_admin::describe_allow(&cfg.allow_from)
            ),
        ));
    }
    let cfg = match remote_admin::load_client(paths) {
        Ok(Some(c)) => c,
        Ok(None) => {
            if let Some(url) = client::remote_pool_in_use(paths) {
                out.push(
                    Check::new(
                        Level::Info,
                        "remote management",
                        format!("not set up for {}", client::pool_words(&url)),
                    )
                    .hint(client::setup_remote_hint(paths, &url)),
                );
            }
            return out;
        }
        Err(e) => {
            out.push(Check::new(
                Level::Fail,
                "remote management",
                format!("{e:#}"),
            ));
            return out;
        }
    };
    let label = format!("remote management {}", cfg.url);
    let checked = match Client::remote(&cfg.url, cfg.key.clone()) {
        Ok(c) => tokio::time::timeout(std::time::Duration::from_secs(10), c.check_manage())
            .await
            .unwrap_or_else(|_| Err(anyhow::anyhow!("no answer within 10 s"))),
        Err(e) => Err(e),
    };
    out.push(match checked {
        Ok(()) => Check::new(
            Level::Ok,
            label,
            "the pool takes this machine's remote admin key",
        ),
        Err(e) => Check::new(Level::Fail, label, format!("{e:#}")),
    });
    out
}
