//! Bare `pooltime` (no command): a short status, then a pointer to `pooltime --help`.
//!
//! ```text
//! pooltime 1.19.0
//! pool      http://pool-host:3460 (another machine): up, pooltime 1.19.0, 3 of 4 accounts ready
//!           managed from here (remote admin key)
//! alerts    acct-b needs login (never_logged_in)
//! profiles  claude-personal → http://pool-host:3460 · default → own login
//! fleet     agent running, server https://fleet-host:3461
//! view      configured, server https://fleet-host:3461
//! run `pooltime --help` for commands
//! ```
//!
//! Everything is gathered at once under one deadline ([`BUDGET`]), each network call with a
//! shorter timeout of its own, so it never hangs: an unreachable pool reads "down" or
//! "unreachable". Only `/health` and, when the pool can be managed from here, `/api/v1/status`
//! are asked. Colour only on a terminal (and never with `NO_COLOR`).

use std::io::IsTerminal;
use std::net::SocketAddr;
use std::path::Path;
use std::time::Duration;

use super::client::{self, Client};
use crate::claude_code::remote::{self, Health, HealthState, Route};
use crate::config::{Config, Paths};
use crate::server::health::probe_addr;

/// The whole command's deadline (above the worst case of its three rounds of [`CALL`]s).
const BUDGET: Duration = Duration::from_millis(4500);
/// Each round of requests'.
const CALL: Duration = Duration::from_millis(1200);

/// Where the pool is and what it said.
#[derive(Debug, Clone, PartialEq)]
pub enum Pool {
    /// This machine's pool at `addr`; `health` when it answered.
    Local {
        addr: SocketAddr,
        health: Option<Health>,
    },
    /// A pool on another machine.
    Remote { url: String, health: Health },
    /// Neither: nothing runs here and no profile uses a remote pool.
    None { addr: SocketAddr },
}

/// Whether management commands work from here.
#[derive(Debug, Clone, PartialEq, Eq)]
pub enum Manage {
    /// Yes (`remote`: with the remote admin key).
    Yes { remote: bool },
    /// No; how to fix it.
    No(String),
    /// Not asked (the pool is down).
    Unknown,
}

/// Everything the overview shows.
#[derive(Debug, Clone, PartialEq)]
pub struct Facts {
    pub version: String,
    /// Why `config.toml` could not be loaded (the rest then goes by the defaults).
    pub config_trouble: Option<String>,
    pub pool: Pool,
    pub manage: Manage,
    /// Alert lines from `/api/v1/status` (when it could be read).
    pub alerts: Option<Vec<String>>,
    /// `(profile id, where it points)`.
    pub profiles: Vec<(String, String)>,
    /// `None`: not joined to a fleet.
    pub agent: Option<Agent>,
    /// The fleet server a view is joined to.
    pub view: Option<String>,
}

#[derive(Debug, Clone, PartialEq, Eq)]
pub struct Agent {
    pub server: String,
    /// `None`: not installed as a service, or the service manager did not say.
    pub running: Option<bool>,
    /// MCP servers whose sign-in this machine moved to the fleet server's broker.
    pub adopted: Vec<String>,
}

pub async fn run(paths: &Paths) -> anyhow::Result<i32> {
    let home = crate::config::home_dir();
    let facts = match tokio::time::timeout(BUDGET, gather(paths, home.as_deref())).await {
        Ok(f) => f,
        // Should not happen (every call is bounded): say so rather than hang.
        Err(_) => {
            println!("pooltime {}", env!("CARGO_PKG_VERSION"));
            println!("status: no answer in time");
            println!("{}", HELP_HINT);
            return Ok(0);
        }
    };
    let color = std::io::stdout().is_terminal()
        && std::env::var_os("NO_COLOR").is_none_or(|v| v.is_empty());
    print!("{}", render(&facts, color));
    Ok(0)
}

const HELP_HINT: &str = "run `pooltime --help` for commands";

async fn gather(paths: &Paths, home: Option<&Path>) -> Facts {
    let (cfg, config_trouble) = match Config::load(paths) {
        Ok(c) => (c, None),
        Err(e) => (Config::default(), Some(format!("{e:#}"))),
    };
    let addr = probe_addr(cfg.host, cfg.port);
    let remote_cfg = crate::remote_admin::load_client(paths).ok().flatten();
    let remote_url = remote_cfg
        .as_ref()
        .map(|c| c.url.clone())
        .or_else(|| client::remote_pool_in_use(paths));

    let local = async {
        let http = remote::http_client().ok()?;
        let h = timed(remote::probe_health(&http, &format!("http://{addr}"))).await;
        (h.state != HealthState::NotPooltime && !matches!(h.state, HealthState::Unreachable(_)))
            .then_some(h)
    };
    let remote_health = async {
        let url = remote_url.as_ref()?;
        let http = remote::http_client().ok()?;
        Some(timed(remote::probe_health(&http, url)).await)
    };
    let fleet = tokio::task::spawn_blocking({
        let paths = paths.clone();
        move || (agent(&paths), view(&paths))
    });
    let (local, remote_health) = tokio::join!(local, remote_health);

    let up = |h: &Option<Health>| {
        h.as_ref()
            .is_some_and(|h| matches!(h.state, HealthState::Ok | HealthState::Draining))
    };
    let (manage, alerts, managed_remote) = if up(&local) || up(&remote_health) {
        manage_and_alerts(paths).await
    } else {
        (Manage::Unknown, None, false)
    };
    let pool = match (local, remote_url, remote_health) {
        // What answers here is a relay or tunnel to the remote pool management goes to.
        (_, Some(url), Some(health)) if managed_remote => Pool::Remote { url, health },
        (Some(h), _, _) => Pool::Local {
            addr,
            health: Some(h),
        },
        (None, Some(url), Some(health)) => Pool::Remote { url, health },
        (None, _, _) => Pool::None { addr },
    };
    let (agent, view) = match tokio::time::timeout(CALL, fleet).await {
        Ok(Ok(x)) => x,
        _ => (None, None),
    };
    Facts {
        version: env!("CARGO_PKG_VERSION").to_string(),
        config_trouble,
        pool,
        manage,
        alerts,
        profiles: profiles(home, cfg.port),
        agent,
        view,
    }
}

/// `f`, or "no answer" after [`CALL`].
async fn timed(f: impl std::future::Future<Output = Health>) -> Health {
    tokio::time::timeout(CALL, f).await.unwrap_or(Health {
        state: HealthState::Unreachable("no answer in time".into()),
        accounts: None,
        available: None,
        version: None,
    })
}

/// Whether the pool can be managed from here, its alerts, and whether management goes to the
/// remote pool.
async fn manage_and_alerts(paths: &Paths) -> (Manage, Option<Vec<String>>, bool) {
    let found = tokio::time::timeout(CALL, client::find_managed(paths)).await;
    let c: Client = match found {
        Ok(Ok(Some(c))) => c,
        Ok(Ok(None)) => return (Manage::No(client::not_running_hint(paths)), None, false),
        Ok(Err(e)) => return (Manage::No(format!("{e:#}")), None, false),
        Err(_) => return (Manage::Unknown, None, false),
    };
    let (check, status) = tokio::join!(
        tokio::time::timeout(CALL, c.check_manage()),
        tokio::time::timeout(CALL, c.get("/api/v1/status")),
    );
    let manage = match check {
        Ok(Ok(())) => Manage::Yes {
            remote: c.is_remote(),
        },
        Ok(Err(e)) => Manage::No(format!("{e:#}")),
        Err(_) => Manage::Unknown,
    };
    let alerts = match status {
        Ok(Ok(v)) => Some(super::status::alerts(&v)),
        _ => None,
    };
    (manage, alerts, c.is_remote())
}

/// Every Claude Code profile under `home` and where it points.
fn profiles(home: Option<&Path>, local_port: u16) -> Vec<(String, String)> {
    let Some(home) = home else {
        return Vec::new();
    };
    crate::claude_code::discover(home)
        .iter()
        .map(|p| {
            (
                p.id.clone(),
                describe_route(&remote::current_route(p), local_port),
            )
        })
        .collect()
}

/// `own login`, `this machine's pool`, or the URL.
pub fn describe_route(r: &Route, local_port: u16) -> String {
    match r {
        Route::Direct => "own login".into(),
        Route::Pool(url) => {
            let local = reqwest::Url::parse(url).is_ok_and(|u| {
                client::is_loopback(&u) && u.port_or_known_default() == Some(local_port)
            });
            if local {
                "this machine's pool".into()
            } else {
                url.clone()
            }
        }
    }
}

fn agent(paths: &Paths) -> Option<Agent> {
    let dir = paths.fleet_dir();
    let cfg = crate::fleet::agent::config::AgentConfig::load(&dir).ok()?;
    let job = crate::fleet::service::Job::new(crate::fleet::service::Role::Agent);
    let running = match crate::fleet::service::status(&job, paths) {
        Ok(crate::fleet::service::Status::Installed { running, .. }) => running,
        _ => None,
    };
    // The default profile's id, as the agent names it (no Claude Code run: this must stay fast).
    let home = crate::config::home_dir().unwrap_or_default();
    let adopted = crate::fleet::agent::profiles::ProfileSet::new(&cfg, &cfg.claude_cli(), &home)
        .map(|s| {
            crate::fleet::agent::adopt::adopted(&dir, &s.default().id)
                .iter()
                .map(crate::fleet::agent::adopt::AdoptedName::label)
                .collect()
        })
        .unwrap_or_default();
    Some(Agent {
        server: cfg.server,
        running,
        adopted,
    })
}

fn view(paths: &Paths) -> Option<String> {
    let dir = paths.fleet_dir();
    if !Path::new(&crate::fleet::view::client::ViewConfig::path(&dir)).is_file() {
        return None;
    }
    crate::fleet::view::client::ViewConfig::load(&dir)
        .ok()
        .map(|v| v.server)
}

/// ANSI styles, or nothing.
struct Paint(bool);

impl Paint {
    fn wrap(&self, code: &str, s: &str) -> String {
        if self.0 {
            format!("\u{1b}[{code}m{s}\u{1b}[0m")
        } else {
            s.to_string()
        }
    }
    fn good(&self, s: &str) -> String {
        self.wrap("32", s)
    }
    fn bad(&self, s: &str) -> String {
        self.wrap("31", s)
    }
    fn warn(&self, s: &str) -> String {
        self.wrap("33", s)
    }
    fn dim(&self, s: &str) -> String {
        self.wrap("2", s)
    }
    fn bold(&self, s: &str) -> String {
        self.wrap("1", s)
    }
}

fn health_text(h: &Health, p: &Paint) -> String {
    match &h.state {
        HealthState::Ok => {
            let mut s = p.good("up");
            if let Some(v) = &h.version {
                s.push_str(&format!(", pooltime {v}"));
            }
            if let (Some(a), Some(n)) = (h.available, h.accounts) {
                let ready = format!("{a} of {n} accounts ready");
                s.push_str(", ");
                s.push_str(&if a == 0 { p.bad(&ready) } else { ready });
            }
            s
        }
        HealthState::Draining => p.warn("restarting"),
        HealthState::NotPooltime => p.bad("answers, but not as a pooltime"),
        HealthState::Unreachable(why) => p.bad(&format!("unreachable ({why})")),
    }
}

/// The overview text.
pub fn render(f: &Facts, color: bool) -> String {
    let p = Paint(color);
    let label = |s: &str| p.bold(&format!("{s:<9}"));
    let mut out = format!("pooltime {}\n", f.version);
    if let Some(why) = &f.config_trouble {
        out.push_str(&format!(
            "{} {} {why}\n",
            label("config"),
            p.bad("not loaded:")
        ));
    }
    let pool = match &f.pool {
        Pool::Local {
            addr,
            health: Some(h),
        } => format!("this machine ({addr}): {}", health_text(h, &p)),
        Pool::Local { addr, health: None } => format!("this machine ({addr}): {}", p.bad("down")),
        Pool::Remote { url, health } => {
            format!("{url} (another machine): {}", health_text(health, &p))
        }
        Pool::None { addr } => format!(
            "{} on this machine ({addr}); start one with `pooltime serve` or `pooltime service \
             install`",
            p.bad("not running")
        ),
    };
    out.push_str(&format!("{} {pool}\n", label("pool")));
    let indent = " ".repeat(10);
    match &f.manage {
        Manage::Yes { remote: true } => out.push_str(&format!(
            "{indent}{}\n",
            p.dim("managed from here (remote admin key)")
        )),
        Manage::Yes { remote: false } => {}
        Manage::No(why) => out.push_str(&format!(
            "{indent}{} {why}\n",
            p.warn("not managed from here:")
        )),
        Manage::Unknown => {}
    }
    if let Some(alerts) = &f.alerts {
        if alerts.is_empty() {
            out.push_str(&format!("{} {}\n", label("alerts"), p.good("none")));
        } else {
            for (i, a) in alerts.iter().enumerate() {
                let head = if i == 0 {
                    label("alerts")
                } else {
                    indent[..9].to_string()
                };
                out.push_str(&format!("{head} {}\n", p.warn(a)));
            }
        }
    }
    let profiles = if f.profiles.is_empty() {
        p.dim("no Claude Code profiles found")
    } else {
        f.profiles
            .iter()
            .map(|(id, to)| format!("{id} → {to}"))
            .collect::<Vec<_>>()
            .join(" · ")
    };
    out.push_str(&format!("{} {profiles}\n", label("profiles")));
    let fleet = match &f.agent {
        None => p.dim("no agent (not joined to a fleet)"),
        Some(a) => {
            let state = match a.running {
                Some(true) => p.good("agent running"),
                Some(false) => p.bad("agent stopped"),
                None => p.warn("agent joined (service not installed or state unknown)"),
            };
            let mut s = format!("{state}, server {}", a.server);
            if !a.adopted.is_empty() {
                s.push_str(&format!(
                    "\n          MCP sign-ins moved to the broker: {}",
                    a.adopted.join(", ")
                ));
            }
            s
        }
    };
    out.push_str(&format!("{} {fleet}\n", label("fleet")));
    let view = match &f.view {
        Some(server) => format!("configured, server {server}"),
        None => p.dim("none"),
    };
    out.push_str(&format!("{} {view}\n", label("view")));
    out.push_str(&p.dim(HELP_HINT));
    out.push('\n');
    out
}

#[cfg(test)]
mod tests {
    use super::*;

    fn up(accounts: u64, available: u64) -> Health {
        Health {
            state: HealthState::Ok,
            accounts: Some(accounts),
            available: Some(available),
            version: Some("1.19.0".into()),
        }
    }

    fn facts(pool: Pool) -> Facts {
        Facts {
            version: "1.19.0".into(),
            config_trouble: None,
            pool,
            manage: Manage::Unknown,
            alerts: None,
            profiles: vec![],
            agent: None,
            view: None,
        }
    }

    #[test]
    fn a_remote_pool_managed_from_here() {
        let mut f = facts(Pool::Remote {
            url: "http://pool-host:3460".into(),
            health: up(4, 3),
        });
        f.manage = Manage::Yes { remote: true };
        f.alerts = Some(vec!["acct-b needs login (never_logged_in)".into()]);
        f.profiles = vec![
            ("claude-personal".into(), "http://pool-host:3460".into()),
            ("default".into(), "own login".into()),
        ];
        f.agent = Some(Agent {
            server: "https://fleet-host:3461".into(),
            running: Some(true),
            adopted: vec!["chat".into()],
        });
        f.view = Some("https://fleet-host:3461".into());
        let out = render(&f, false);
        assert!(out.starts_with("pooltime 1.19.0\n"), "{out}");
        assert!(
            out.contains("pool      http://pool-host:3460 (another machine): up, pooltime 1.19.0, 3 of 4 accounts ready"),
            "{out}"
        );
        assert!(
            out.contains("managed from here (remote admin key)"),
            "{out}"
        );
        assert!(out.contains("alerts    acct-b needs login"), "{out}");
        assert!(
            out.contains("profiles  claude-personal → http://pool-host:3460 · default → own login"),
            "{out}"
        );
        assert!(
            out.contains("fleet     agent running, server https://fleet-host:3461"),
            "{out}"
        );
        assert!(
            out.contains("\n          MCP sign-ins moved to the broker: chat\n"),
            "{out}"
        );
        assert!(out.contains("view      configured"), "{out}");
        assert!(
            out.trim_end()
                .ends_with("run `pooltime --help` for commands"),
            "{out}"
        );
        assert!(!out.contains('\u{1b}'), "no colour off a terminal");
        assert!(render(&f, true).contains("\u{1b}[32mup\u{1b}[0m"));
    }

    #[test]
    fn an_unreachable_or_absent_pool_degrades() {
        let f = facts(Pool::Remote {
            url: "http://pool-host:3460".into(),
            health: Health {
                state: HealthState::Unreachable("no answer in time".into()),
                accounts: None,
                available: None,
                version: None,
            },
        });
        let out = render(&f, false);
        assert!(out.contains("unreachable (no answer in time)"), "{out}");
        assert!(!out.contains("alerts"), "{out}");
        let addr: SocketAddr = "127.0.0.1:3460".parse().unwrap();
        let out = render(&facts(Pool::None { addr }), false);
        assert!(out.contains("not running on this machine"), "{out}");
        assert!(out.contains("fleet     no agent"), "{out}");
        assert!(out.contains("view      none"), "{out}");
        let mut f = facts(Pool::Local {
            addr,
            health: Some(up(2, 2)),
        });
        f.manage = Manage::No("the pool refused this machine's key".into());
        f.alerts = Some(vec![]);
        let out = render(&f, false);
        assert!(out.contains("this machine (127.0.0.1:3460): up"), "{out}");
        assert!(
            out.contains("not managed from here: the pool refused"),
            "{out}"
        );
        assert!(out.contains("alerts    none"), "{out}");
    }

    #[test]
    fn routes_read_for_people() {
        assert_eq!(describe_route(&Route::Direct, 3460), "own login");
        let pool = |u: &str| describe_route(&Route::Pool(u.into()), 3460);
        assert_eq!(pool("http://127.0.0.1:3460"), "this machine's pool");
        assert_eq!(pool("http://localhost:3460"), "this machine's pool");
        assert_eq!(pool("http://127.0.0.1:3461"), "http://127.0.0.1:3461");
        assert_eq!(pool("http://pool-host:3460"), "http://pool-host:3460");
    }

    #[tokio::test]
    async fn gather_is_bounded_with_nothing_running() {
        let d = tempfile::tempdir().unwrap();
        let paths = Paths::under(d.path());
        paths.ensure().unwrap();
        // Port 1: nothing listens there.
        std::fs::write(&paths.config, "port = 1\n").unwrap();
        let t = std::time::Instant::now();
        let home = d.path().join("home");
        let f = gather(&paths, Some(&home)).await;
        assert!(t.elapsed() < BUDGET + Duration::from_secs(1));
        assert!(matches!(f.pool, Pool::None { .. }), "{f:?}");
        assert_eq!(f.manage, Manage::Unknown);
    }
}
