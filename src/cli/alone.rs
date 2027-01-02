//! Fleet mode on one Mac, for somebody who has only the pool (#658): `pooltime assistant` turns it on with one
//! yes, `pooltime fleet off` takes it back.
//!
//! What it turns on: the fleet server in the pool's own process, on 127.0.0.1 only; this machine and an admin
//! view, joined to it; the agent as a service. Each has its own token, in `agent.toml` and `view.toml` (0600).
//! Claude Code gets neither: its sessions reach the server's tools through the agent's loopback relay with a key
//! of no use elsewhere ([`crate::fleet::agent::mcp_relay`]).
//!
//! [`Record`] says how far it is, and is written before anything is changed, so what stopped halfway can always
//! be taken back. Without it nothing here touches a machine: one that is in a fleet already stays as it is.

use std::io::{IsTerminal, Write};
use std::net::{Ipv4Addr, SocketAddr, TcpListener};
use std::path::{Path, PathBuf};
use std::time::{Duration, Instant};

use anyhow::{bail, ensure, Context};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::claude_code::Profile;
use crate::config::{Config, FleetCfg, Paths};
use crate::fleet::agent::{
    self, mcp::FLEET_MCP_NAME, mcp_relay, peer_settings, peers, AgentConfig,
};
use crate::fleet::list::Running;
use crate::fleet::proto::capability;
use crate::fleet::server::auth::{valid_name, CodeTrust, FleetAuth, Role, JOIN_TTL};
use crate::fleet::server::{join_url, weights};
use crate::fleet::service::{self, Job};
use crate::fleet::view::client::{self as view_client, Client, ViewConfig};
use crate::fleet::view::model::wrap;
use crate::fleet::{ssh, tls};
use crate::fsutil::FileLock;
use crate::service::{launchd, Backend, Env, Runner, SystemRunner};
use crate::supervisor::proto::live_state;

/// How long each of the two services may take until it answers.
const UP_WITHIN: Duration = Duration::from_secs(60);

/// Where the server and the relay listen on 127.0.0.1 (`SERVER,RELAY`).
#[derive(Clone, Copy, Debug, PartialEq, Eq)]
pub struct Ports {
    server: u16,
    relay: u16,
}

impl Default for Ports {
    fn default() -> Self {
        Ports {
            server: FleetCfg::default().port,
            relay: agent::inference::DEFAULT_PORT,
        }
    }
}

impl std::str::FromStr for Ports {
    type Err = String;

    fn from_str(s: &str) -> Result<Ports, String> {
        let port = |p: &str| p.trim().parse::<u16>().ok().filter(|p| *p != 0);
        let both = s
            .split_once(',')
            .and_then(|(a, b)| Some((port(a)?, port(b)?)));
        match both.filter(|(a, b)| a != b) {
            Some((server, relay)) => Ok(Ports { server, relay }),
            None => Err("two ports: SERVER,RELAY".into()),
        }
    }
}

#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
pub enum Is {
    #[default]
    Off,
    /// Being turned on or off, or that stopped halfway.
    Between,
    On,
}

/// A file of the profile as it was before.
#[derive(Clone, Debug, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Before {
    Missing,
    /// As Claude Code writes it: taking a key out again leaves the same bytes.
    Usual,
    /// Laid out otherwise: kept as it was under this name, until it is off again.
    Kept(String),
}

/// What was turned on here (`fleet/alone.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub is: Is,
    machine: String,
    view: String,
    /// `CLAUDE_CONFIG_DIR`, when it was set.
    config_dir: Option<PathBuf>,
    /// The agent's service may be there.
    service: bool,
    /// `[fleet]` in `config.toml` was changed.
    server: bool,
    files: Vec<(PathBuf, Before)>,
}

impl Record {
    fn path(fleet: &Path) -> PathBuf {
        fleet.join("alone.json")
    }

    /// `None`: fleet mode was never turned on this way here.
    pub fn load(fleet: &Path) -> anyhow::Result<Option<Record>> {
        let path = Self::path(fleet);
        match crate::fsutil::read_own_file(&path) {
            Ok(text) => serde_json::from_str(&text)
                .map(Some)
                .with_context(|| format!("parse {}", path.display())),
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => Ok(None),
            Err(e) => Err(e).with_context(|| format!("read {}", path.display())),
        }
    }

    fn save(&self, fleet: &Path) -> anyhow::Result<()> {
        let text = serde_json::to_vec_pretty(self)?;
        crate::fsutil::atomic_write(&Self::path(fleet), &text, 0o600)
            .context("write fleet/alone.json")?;
        Ok(())
    }

    fn profile(&self, home: &Path) -> Profile {
        let dir = self.config_dir.clone();
        Profile::from_dir(&dir.unwrap_or_else(|| home.join(".claude")), home)
    }
}

/// Why it isn't turned on: what is in the way, and the one thing to do.
#[derive(Debug, PartialEq, Eq)]
struct Stop {
    says: String,
    todo: &'static str,
}

fn stop<T>(says: impl Into<String>, todo: &'static str) -> Result<T, Stop> {
    Err(Stop {
        says: says.into(),
        todo,
    })
}

const AGAIN: &str = "Then run pooltime assistant again.";

/// This Mac has something of a fleet that wasn't made here: that is its owner's, and stays as it is.
fn in_a_fleet(paths: &Paths, cfg: &FleetCfg, record: Option<&Record>, loaded: bool) -> bool {
    let fleet = paths.fleet_dir();
    let there = |f: &str| fleet.join(f).symlink_metadata().is_ok();
    let bare = FleetCfg {
        enabled: cfg.enabled,
        ..FleetCfg::default()
    };
    there("agent.toml")
        || there("view.toml")
        || (record.is_none() && there("fleet.db"))
        || cfg.enabled
        || *cfg != bare
        || loaded
}

/// Whether launchd has a service of the fleet, whoever's it is: a label is there once for each user.
fn service_loaded(env: &Env, r: &dyn Runner) -> bool {
    [service::Role::Agent, service::Role::Server]
        .map(Job::new)
        .iter()
        .any(|job| {
            let target = format!("gui/{}/{}", env.uid, job.label());
            let loaded = r.run("launchctl", &["print", &target]);
            loaded.is_ok_and(|o| o.success)
                || service::definition_path(job, env).exists()
                || service::daemon_path(job).exists()
        })
}

/// The pool that runs here as a service is the one of this pooltime home, and can take a new server in
/// without a pause.
fn pool_is_ours(env: &Env, r: &dyn Runner) -> bool {
    let Some(state) = live_state(&env.paths) else {
        return false;
    };
    let target = format!("gui/{}/{}", env.uid, launchd::LABEL);
    let job = r.run("launchctl", &["print", &target]);
    let pid = job.ok().and_then(|o| launchd::parse_print(&o.stdout).pid);
    pid == Some(state.pid) && Backend::Launchd.supervised(env) == Some(true)
}

fn free(port: u16) -> bool {
    TcpListener::bind((Ipv4Addr::LOCALHOST, port)).is_ok()
}

/// The ports of the server and the relay. Nothing is turned on where one is taken: without the relay a session
/// could only be given the token itself, which never happens.
fn ports_free(Ports { server, relay }: Ports) -> Result<(), Stop> {
    match [server, relay].into_iter().find(|p| !free(*p)) {
        None => Ok(()),
        Some(p) => stop(
            format!(
                "Another program uses port {p} on this Mac, and the session list needs it. Nothing was \
                 changed."
            ),
            "Close that program, then run pooltime assistant again.",
        ),
    }
}

/// The version in what `claude --version` says: `2.1.358 (Claude Code)`.
fn first_word(said: &[u8]) -> String {
    let said = String::from_utf8_lossy(said);
    said.split_whitespace()
        .next()
        .unwrap_or_default()
        .to_owned()
}

/// `claude --version`, as the agent's service will find it.
async fn claude_fits() -> Result<(), Stop> {
    let mut claude = tokio::process::Command::new("claude");
    claude
        .arg("--version")
        .stdin(std::process::Stdio::null())
        .kill_on_drop(true);
    let said = tokio::time::timeout(Duration::from_secs(20), claude.output()).await;
    let said = said
        .ok()
        .and_then(Result::ok)
        .filter(|o| o.status.success());
    let Some(version) = said.map(|o| first_word(&o.stdout)) else {
        return stop(
            "Claude Code doesn't answer here (claude --version). Nothing was changed.",
            "Install it, or add it to your PATH, then run pooltime assistant again.",
        );
    };
    match peers::peers_gate(Some(&version), &[]) {
        Ok(()) => Ok(()),
        Err(_) => stop(
            "Claude Code on this Mac is too old for an assistant. Nothing was changed.",
            "Update it: claude update, then run pooltime assistant again.",
        ),
    }
}

/// What `pooltime assistant` does before the list can open.
pub enum Next {
    /// The list is on (`now`: just turned on).
    Open {
        now: bool,
    },
    /// This Mac's fleet, or the lack of one, isn't for here to change.
    NotHere,
    Over(i32),
}

struct Said {
    color: bool,
}

impl Said {
    fn new() -> Said {
        let color = std::io::stdout().is_terminal() && std::env::var_os("NO_COLOR").is_none();
        Said { color }
    }

    fn paint(&self, code: &str, text: &str) -> String {
        match self.color {
            true => format!("\x1b[{code}m{text}\x1b[0m"),
            false => text.to_owned(),
        }
    }

    fn grey(&self, text: &str) {
        println!("{}", self.paint("90", text));
    }

    /// What goes on now, until [`Said::over`]; only where it can be wiped again.
    fn meanwhile(&self, text: &str) {
        if self.color {
            print!("{}", self.paint("90", text));
            let _ = std::io::stdout().flush();
        }
    }

    fn over(&self) {
        if self.color {
            print!("\r\x1b[K");
        }
    }

    fn done(&self, text: &str) {
        println!("{} {text}", self.paint("32", "✓"));
    }

    fn heed(&self, says: &str, todo: &str) {
        for (i, l) in says.lines().flat_map(|l| wrap(l, 74)).enumerate() {
            let sign = if i == 0 {
                self.paint("33", "!")
            } else {
                " ".into()
            };
            println!("{sign} {l}");
        }
        for l in wrap(todo, 74) {
            println!("  {}", self.paint("1", &l));
        }
    }
}

async fn asks(question: &str, otherwise: bool) -> anyhow::Result<bool> {
    print!("{question} [{}] ", if otherwise { "Y/n" } else { "y/N" });
    std::io::stdout().flush()?;
    let Some(answer) = super::client::read_line().await? else {
        // The end of what is typed is no yes.
        println!();
        return Ok(false);
    };
    Ok(match answer.trim().to_ascii_lowercase().as_str() {
        "" => otherwise,
        "y" | "yes" => true,
        _ => false,
    })
}

const LINUX: &str = "\
An assistant needs a Mac for now: only there can pooltime pass messages between
Claude Code sessions. Nothing was changed.

With a Mac that stays on, this machine can use one too:
  https://github.com/chrisjenx/pooltime/blob/main/docs/fleet.md#setup";

fn question(profile: &str) -> [String; 2] {
    [
        "An assistant works through pooltime's session list, and that is off on this Mac.".into(),
        format!(
            "Turning it on starts a second background service, for that list. Only this Mac can reach it. It \
             also gives your Claude Code sessions (profile: {profile}) tools to start and to message each other."
        ),
    ]
}

const UNDO: &str =
    "Undo it with: pooltime fleet off. Your phone and other machines can be added later.";

/// Turn the session list on, if this Mac has only the pool and its owner says yes. `dir`: where they are.
pub async fn offer(paths: &Paths, dir: &Path, ports: Option<Ports>) -> anyhow::Result<Next> {
    let fleet = paths.fleet_dir();
    let record = Record::load(&fleet)?;
    let said = Said::new();
    let view = ViewConfig::path(&fleet).exists();
    match record.as_ref().map(|r| r.is) {
        Some(Is::On) if view => return Ok(Next::Open { now: false }),
        // Halfway, or something of it was taken away by hand: back to a start that is known.
        Some(Is::On | Is::Between) => {
            if !std::io::stdin().is_terminal() {
                said.heed(
                    "Turning the session list on or off stopped halfway.",
                    FINISH,
                );
                return Ok(Next::Over(1));
            }
            println!("Turning the session list on or off stopped halfway. Taking back what is left of it…");
            let Some(_held) = hold(&fleet, &said)? else {
                return Ok(Next::Over(1));
            };
            if !undone(paths, &said).await {
                said.heed("Not all of it could be undone.", FINISH);
                return Ok(Next::Over(1));
            }
            println!();
        }
        _ if view => return Ok(Next::Open { now: false }),
        _ => {}
    }
    if !cfg!(target_os = "macos") {
        let cfg = Config::load_file(paths)?;
        if in_a_fleet(paths, &cfg.fleet, record.as_ref(), false) {
            return Ok(Next::NotHere);
        }
        println!("{LINUX}");
        return Ok(Next::Over(1));
    }
    let env = Env::from_process(paths)?;
    let cfg = Config::load_file(paths)?;
    let loaded = service_loaded(&env, &SystemRunner);
    if in_a_fleet(paths, &cfg.fleet, record.as_ref(), loaded) {
        return Ok(Next::NotHere);
    }
    let config_dir = std::env::var_os("CLAUDE_CONFIG_DIR").filter(|d| !d.is_empty());
    let new = Record {
        config_dir: config_dir.map(PathBuf::from),
        ..Record::default()
    };
    let ports = ports.unwrap_or_default();
    let fits = match pool_is_ours(&env, &SystemRunner) {
        false => stop(
            "pooltime doesn't run as a background service here, and the session list runs with it. Nothing \
             was changed.",
            "Start it: pooltime service install, then run pooltime assistant again.",
        ),
        true => match ports_free(ports) {
            Ok(()) => claude_fits().await,
            taken => taken,
        },
    };
    if let Err(Stop { says, todo }) = fits {
        said.heed(&says, todo);
        return Ok(Next::Over(1));
    }
    println!();
    let [what, does] = question(&new.profile(&env.home).id);
    println!("{what}\n");
    for l in wrap(&does, 80) {
        println!("{l}");
    }
    said.grey(UNDO);
    println!();
    if !std::io::stdin().is_terminal() {
        println!("Nothing was changed: run it in a terminal to say yes.");
        return Ok(Next::Over(1));
    }
    if !asks("Turn it on?", true).await? {
        println!("Nothing was changed.");
        return Ok(Next::Over(1));
    }
    let Some(_held) = hold(&fleet, &said)? else {
        return Ok(Next::Over(1));
    };
    // Another one may have turned it on while this one asked.
    if Record::load(&fleet)?.is_some_and(|r| r.is != Is::Off) {
        said.heed("Something else turned it on meanwhile.", AGAIN);
        return Ok(Next::Over(1));
    }
    said.meanwhile("Turning it on. This can take a minute…");
    let went = turn_on(paths, &env, new, ports, dir).await;
    said.over();
    match went {
        Ok(()) => Ok(Next::Open { now: true }),
        Err(e) => {
            let back = undone(paths, &said).await;
            let (rest, todo) = match back {
                true => (
                    "All of it was undone, and your pool runs as before.",
                    "To try again: pooltime assistant",
                ),
                false => ("Not all of it could be undone.", FINISH),
            };
            said.heed(&format!("It didn't turn on: {e}.\n{rest}"), todo);
            // The cause in its own words, for whoever looks into it.
            let cause: Vec<String> = e.chain().skip(1).map(ToString::to_string).collect();
            if !cause.is_empty() {
                said.grey(&format!("  ({})", cause.join(": ")));
            }
            Ok(Next::Over(1))
        }
    }
}

const FINISH: &str = "Finish that with: pooltime fleet off";

/// That it is on, and what comes now.
pub fn say_on(name: Option<&str>) {
    let opens = match name {
        Some(n) => format!("on. Opening the set-up for {n}…"),
        None => "on. Opening the session list…".into(),
    };
    Said::new().done(&opens);
}

/// The name of the repository that `dir` is in.
pub fn repo_name(dir: &Path) -> Option<String> {
    let root = crate::fleet::agent::sync::main_root(dir, None);
    let name = root.join(".git").exists().then(|| root.file_name())??;
    Some(
        name.to_string_lossy()
            .chars()
            .filter(|c| !c.is_control())
            .collect(),
    )
}

/// Only one at a time turns it on or off.
fn hold(fleet: &Path, said: &Said) -> anyhow::Result<Option<FileLock>> {
    tls::create_private_dir(fleet)?;
    let lock = FileLock::try_acquire(&fleet.join("alone.lock"))?;
    if lock.is_none() {
        said.heed(
            "Another pooltime turns the session list on or off right now.",
            AGAIN,
        );
    }
    Ok(lock)
}

/// A name for this machine that the server takes.
fn machine_name(host: &str) -> String {
    let ok = valid_name(host) && !ssh::alias_like(host) && host.len() <= 50;
    if ok { host } else { "this-mac" }.to_owned()
}

/// Where the repository of `dir` lies, for the agent: the folder that it is in, so that its neighbours are
/// there too, unless that is the home folder or higher.
fn place(dir: &Path, home: &Path) -> Option<(Option<String>, PathBuf)> {
    let root = crate::fleet::agent::sync::main_root(dir, None);
    if !root.join(".git").exists() || home.starts_with(&root) {
        return None;
    }
    let parent = root.parent()?;
    if home.starts_with(parent) {
        let name = root.file_name()?.to_string_lossy().into_owned();
        return Some((Some(name), root.clone()));
    }
    Some((None, parent.to_owned()))
}

async fn until<T>(within: Duration, mut look: impl AsyncFnMut() -> Option<T>) -> Option<T> {
    let end = Instant::now() + within;
    loop {
        if let Some(v) = look().await {
            return Some(v);
        }
        if Instant::now() >= end {
            return None;
        }
        tokio::time::sleep(Duration::from_millis(300)).await;
    }
}

async fn turn_on(
    paths: &Paths,
    env: &Env,
    mut record: Record,
    Ports { server, relay }: Ports,
    dir: &Path,
) -> anyhow::Result<()> {
    let fleet = paths.fleet_dir();
    let profile = record.profile(&env.home);
    record.is = Is::Between;
    record.machine = machine_name(&crate::plugins::source::local::short_hostname());
    record.view = format!("{}-view", record.machine);
    record.files = vec![
        as_it_is(&profile.settings_json, &fleet, "alone-settings.json")?,
        as_it_is(&profile.claude_json, &fleet, "alone-claude.json")?,
    ];
    record.server = true;
    record.save(&fleet)?;

    weights::rewrite(paths, |text| switch_on(text, server))
        .context("config.toml could not be changed")?;
    restart_pool(env).context("the pool did not take it in")?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server));
    let up = async || tokio::net::TcpStream::connect(addr).await.ok();
    until(UP_WITHIN, up)
        .await
        .context("the server of the list did not answer")?;

    let material = tls::load_or_create(&fleet.join("tls"), None)?;
    let auth = FleetAuth::open(&fleet.join("fleet.db"))?;
    let code = |role, name: &str| {
        let url = join_url("127.0.0.1", server);
        let trust = CodeTrust::Pinned(&material.fingerprint);
        auth.create_join_code(role, name, JOIN_TTL, &url, trust)
    };
    let joins = "this Mac could not join its own list";
    agent::join(&fleet, &code(Role::Machine, &record.machine)?)
        .await
        .context(joins)?;
    view_client::join(&fleet, &code(Role::Admin, &record.view)?)
        .await
        .context(joins)?;
    let at = place(dir, &env.home);
    let cfg = AgentConfig::update(&fleet, |c| {
        c.alone = true;
        c.claude_config_dir = record.config_dir.clone();
        c.inference.port = relay;
        // It is somebody's only computer: nothing of theirs is removed unasked.
        c.cleanup.mode = agent::config::CleanupMode::Off;
        // There is no fleet whose keys it could need.
        c.secrets.fleet_login = Some(false);
        match at {
            Some((Some(name), root)) => {
                c.repos.insert(name, root.to_string_lossy().into_owned());
            }
            Some((None, folder)) => c.repo_roots = vec![folder.to_string_lossy().into_owned()],
            None => {}
        }
        Ok(())
    })?;

    record.service = true;
    record.save(&fleet)?;
    let starts = "its background service didn't start";
    service::install(
        &Job::new(service::Role::Agent),
        &["agent".into(), "run".into()],
        paths,
        service::Options::default(),
    )
    .context(starts)?;
    let client = Client::new(&ViewConfig::load(&fleet)?)?;
    let there = async || {
        let snap = client.snapshot().await.ok()?;
        let its = snap.machines.iter().find(|m| m.name == cfg.machine)?;
        let hears = its
            .capabilities
            .iter()
            .any(|c| c == capability::PEERS_INBOUND);
        (its.online && hears).then_some(())
    };
    until(UP_WITHIN, there).await.context(starts)?;
    let tools = async || {
        let url = tools_url(&cfg, &profile.id);
        let told = || {
            let text = std::fs::read(&profile.claude_json).ok()?;
            let v: Value = serde_json::from_slice(&text).ok()?;
            Some(v["mcpServers"][FLEET_MCP_NAME]["url"] == url)
        };
        (told() == Some(true) && tools_answer(&cfg, &url).await).then_some(())
    };
    until(UP_WITHIN, tools)
        .await
        .context("Claude Code's sessions could not reach its tools")?;
    record.is = Is::On;
    record.save(&fleet)
}

/// Where Claude Code calls the sessions' tools.
fn tools_url(cfg: &AgentConfig, profile: &str) -> String {
    format!(
        "{}{}{profile}",
        cfg.inference.relay_url(),
        crate::fleet::proto::FLEET_MCP_PREFIX
    )
}

/// Whether the sessions' tools answer there, with the key Claude Code will show.
async fn tools_answer(cfg: &AgentConfig, url: &str) -> bool {
    let Ok(http) = reqwest::Client::builder().no_proxy().build() else {
        return false;
    };
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
    let sent = http
        .post(url)
        .bearer_auth(mcp_relay::local_key(&cfg.token))
        .header("content-type", "application/json")
        .timeout(Duration::from_secs(15))
        .body(ping);
    sent.send().await.is_ok_and(|r| r.status().is_success())
}

fn restart_pool(env: &Env) -> anyhow::Result<()> {
    // Asked of launchd by its label, which another pooltime home may have by now.
    ensure!(
        pool_is_ours(env, &SystemRunner),
        "the pool of {} doesn't run as a service",
        env.paths.home.display()
    );
    crate::service::restart(Backend::Launchd, env, &SystemRunner).map(drop)
}

/// `text` of `config.toml` with the fleet server on, for this machine only.
fn switch_on(text: &str, port: u16) -> anyhow::Result<String> {
    use toml_edit::{value, Item, Table};
    let mut doc = crate::config::parse_to_edit(text)?;
    let new = !doc.contains_key("fleet");
    let table = doc.entry("fleet").or_insert_with(|| {
        let mut t = Table::new();
        if !text.is_empty() {
            t.decor_mut().set_prefix("\n");
        }
        Item::Table(t)
    });
    let table = table.as_table_like_mut().context("fleet is not a table")?;
    table.insert("enabled", value(true));
    if new {
        table.insert("bind", value("127.0.0.1"));
        if port != FleetCfg::default().port {
            table.insert("port", value(i64::from(port)));
        }
    }
    Ok(doc.to_string())
}

/// `text` with it off again: as it was, unless its owner added something since.
fn switch_off(text: &str) -> anyhow::Result<String> {
    let mut doc = crate::config::parse_to_edit(text)?;
    let Some(table) = doc.get_mut("fleet").and_then(|f| f.as_table_like_mut()) else {
        return Ok(text.to_owned());
    };
    let ours = table.iter().all(|(k, v)| match k {
        "enabled" | "port" => true,
        "bind" => v.as_str() == Some("127.0.0.1"),
        _ => false,
    });
    match ours {
        true => drop(doc.remove("fleet")),
        false => drop(table.insert("enabled", toml_edit::value(false))),
    }
    Ok(doc.to_string())
}

/// What `file` is now, so that it can be put back to the byte. Copied only when taking keys out again
/// would leave it laid out otherwise.
fn as_it_is(file: &Path, fleet: &Path, name: &str) -> anyhow::Result<(PathBuf, Before)> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((file.to_owned(), Before::Missing))
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let v: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not valid JSON", file.display()))?;
    ensure!(v.is_object(), "{} is not a JSON object", file.display());
    let mut usual = serde_json::to_vec_pretty(&v)?;
    usual.push(b'\n');
    if usual == bytes {
        return Ok((file.to_owned(), Before::Usual));
    }
    crate::fsutil::atomic_write(&fleet.join(name), &bytes, 0o600).context("keep a copy of it")?;
    Ok((file.to_owned(), Before::Kept(name.to_owned())))
}

/// Put `file` back to the byte, if nobody else changed anything in it since.
fn as_it_was(file: &Path, before: &Before, fleet: &Path) -> anyhow::Result<()> {
    let kept = match before {
        Before::Usual => return Ok(()),
        Before::Missing => None,
        Before::Kept(name) => match std::fs::read(fleet.join(name)) {
            Ok(b) => Some(b),
            // Put back by an earlier try.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).context("read the copy kept of it"),
        },
    };
    let was: Value = match &kept {
        Some(b) => serde_json::from_slice(b)?,
        None => json!({}),
    };
    match std::fs::read(file) {
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {}
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
        Ok(now) => {
            let is = serde_json::from_slice::<Value>(&now).ok();
            if is.as_ref().is_some_and(|v| same(v, &was)) {
                match &kept {
                    Some(b) if *b != now => {
                        use std::os::unix::fs::PermissionsExt;
                        let mode = std::fs::metadata(file)?.permissions().mode() & 0o777;
                        // Through a link, as Claude Code's own files may be.
                        let real = file.canonicalize()?;
                        crate::fsutil::atomic_write(&real, b, mode)?;
                    }
                    Some(_) => {}
                    None => std::fs::remove_file(file)?,
                }
            }
        }
    }
    if let Before::Kept(name) = before {
        remove(&fleet.join(name))?;
    }
    Ok(())
}

/// The same, but for an empty `mcpServers` that taking the last one out leaves.
fn same(a: &Value, b: &Value) -> bool {
    let bare = |v: &Value| {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            if o.get("mcpServers").is_some_and(|m| *m == json!({})) {
                o.shift_remove("mcpServers");
            }
        }
        v
    };
    bare(a) == bare(b)
}

fn remove(file: &Path) -> anyhow::Result<()> {
    match std::fs::remove_file(file) {
        Err(e) if e.kind() != std::io::ErrorKind::NotFound => {
            Err(e).with_context(|| format!("remove {}", file.display()))
        }
        _ => Ok(()),
    }
}

/// Take back what the record says was turned on; whether all of it is gone. What didn't go is said.
async fn undone(paths: &Paths, said: &Said) -> bool {
    match undo(paths).await {
        Ok(()) => true,
        Err(e) => {
            said.grey(&format!("  ({e:#})"));
            false
        }
    }
}

/// Each step can be done again, so what stopped halfway is finished by another try.
async fn undo(paths: &Paths) -> anyhow::Result<()> {
    let fleet = paths.fleet_dir();
    let Some(mut record) = Record::load(&fleet)? else {
        bail!("nothing was turned on here");
    };
    record.is = Is::Between;
    record.save(&fleet)?;
    let env = Env::from_process(paths)?;
    let profile = record.profile(&env.home);
    if record.service {
        // First: it writes into the profile while it runs.
        let job = Job::new(service::Role::Agent);
        service::uninstall(&job, paths, service::Options::default())
            .context("its background service could not be removed")?;
        let gone = async || (!service_loaded(&env, &SystemRunner)).then_some(());
        until(UP_WITHIN, gone)
            .await
            .context("its background service still runs")?;
        record.service = false;
        record.save(&fleet)?;
    }
    if AgentConfig::path(&fleet).exists() {
        super::agent::unbroker_all(&fleet).context("the tools are still in Claude Code")?;
    }
    let state = fleet.join(format!("peer-settings-{}.json", profile.id));
    peer_settings::apply(&profile.settings_json, &state, false)?;
    for (file, before) in &record.files {
        as_it_was(file, before, &fleet)?;
    }
    if record.server {
        weights::rewrite(paths, switch_off).context("config.toml could not be changed")?;
        // One that doesn't run reads it when it starts.
        if live_state(paths).is_some() {
            restart_pool(&env).context("the pool still has the list's server")?;
        }
        record.server = false;
        record.save(&fleet)?;
    }
    if fleet.join("fleet.db").exists() {
        let auth = FleetAuth::open(&fleet.join("fleet.db"))?;
        auth.revoke_roles(&record.machine, Some(Role::Machine))?;
        auth.revoke_roles(&record.view, Some(Role::Admin))?;
    }
    for f in [
        "agent.toml",
        "agent-server.pem",
        "view.toml",
        "view-server.pem",
    ] {
        remove(&fleet.join(f))?;
    }
    record.is = Is::Off;
    record.files.clear();
    record.save(&fleet)
}

/// `a`, `a and b`, `a, b and c`.
fn and(all: &[String]) -> String {
    match all {
        [] => String::new(),
        [one] => one.clone(),
        [most @ .., last] => format!("{} and {last}", most.join(", ")),
    }
}

fn what_goes(profile: &str, assistants: &[String], others: &[String]) -> String {
    let its = match assistants.len() {
        0 => "This turns off pooltime's session list on this Mac.".to_owned(),
        n => format!(
            "This turns off pooltime's session list on this Mac,\nand your assistant{} for {} with it.",
            if n == 1 { "" } else { "s" },
            and(assistants)
        ),
    };
    let more = match others {
        [] => String::new(),
        o => format!(
            "\n       {} can't reach this Mac's sessions any more",
            and(o)
        ),
    };
    let list = match assistants {
        [] => "your pool and its accounts, and your sessions".to_owned(),
        [_] => "your pool and its accounts, your sessions, and the\n       assistant's list with what you \
                wrote to it"
            .to_owned(),
        _ => "your pool and its accounts, your sessions, and the\n       assistants' lists with what you \
              wrote to them"
            .to_owned(),
    };
    format!(
        "{its}\n\nGoes   the second background service, and the tools it gave\n       your Claude Code sessions \
         (profile: {profile}){more}\nStays  {list}\n"
    )
}

/// `pooltime fleet off`.
pub async fn off(paths: &Paths, yes: bool) -> anyhow::Result<i32> {
    let fleet = paths.fleet_dir();
    let said = Said::new();
    let record = Record::load(&fleet)?.filter(|r| r.is != Is::Off);
    let Some(record) = record else {
        println!("Nothing to turn off: pooltime assistant didn't turn the session list on here.");
        if AgentConfig::path(&fleet).exists() || ViewConfig::path(&fleet).exists() {
            said.grey(
                "This machine is part of a fleet that was set up otherwise; it stays as it is.",
            );
        }
        return Ok(1);
    };
    let env = Env::from_process(paths)?;
    let client = ViewConfig::load(&fleet).and_then(|c| Client::new(&c)).ok();
    let mut on = Vec::new();
    if let Some(c) = client.as_ref().filter(|_| record.is == Is::On) {
        let lists = tokio::time::timeout(Duration::from_secs(10), c.lists()).await;
        on = lists.ok().and_then(Result::ok).unwrap_or_default();
        on.retain(|h| h.running != Running::Off);
    }
    let names: Vec<String> = (on.iter())
        .map(|h| {
            h.project
                .rsplit('/')
                .next()
                .unwrap_or(&h.project)
                .to_owned()
        })
        .map(|n| n.chars().filter(|c| !c.is_control()).collect())
        .collect();
    let mut others: Vec<String> = Vec::new();
    if fleet.join("fleet.db").exists() {
        let auth = FleetAuth::open(&fleet.join("fleet.db"))?;
        for role in [Role::Machine, Role::View, Role::Admin] {
            others.extend(auth.active_names(role)?);
        }
        others.retain(|n| *n != record.machine && *n != record.view);
        others.sort();
        others.dedup();
    }
    println!();
    for l in what_goes(&record.profile(&env.home).id, &names, &others).lines() {
        match l
            .split_once("  ")
            .filter(|(h, _)| matches!(*h, "Goes" | "Stays"))
        {
            Some((h, rest)) => println!("{}  {rest}", said.paint("1", h)),
            None => println!("{l}"),
        }
    }
    println!();
    if !yes {
        if !std::io::stdin().is_terminal() {
            println!("Nothing was changed: run it in a terminal to say yes, or with --yes.");
            return Ok(1);
        }
        if !asks("Turn it off?", false).await? {
            println!("Nothing was changed.");
            return Ok(1);
        }
    }
    let Some(_held) = hold(&fleet, &said)? else {
        return Ok(1);
    };
    // While the agent still runs: it stops each of them, so that none goes on with nobody to ask.
    for (h, name) in on.iter().zip(&names) {
        let c = client.as_ref().expect("the lists came from it");
        let went = match c.assistant_turn(&h.id, Running::Off).await {
            Ok(None) => None,
            Ok(Some(waits)) => Some(waits),
            Err(e) => Some(format!("{e:#}")),
        };
        if let Some(why) = went {
            said.heed(
                &format!("The assistant for {name} could not be stopped ({why})."),
                "Its session may still be open: see claude agents.",
            );
        }
    }
    said.meanwhile("Turning it off…");
    let gone = undo(paths).await;
    said.over();
    if let Err(e) = gone {
        said.grey(&format!("  ({e:#})"));
        said.heed("Not all of it is off.", "Try again: pooltime fleet off");
        return Ok(1);
    }
    said.done("off. Your pool runs as before.");
    said.grey("Turn it on again with: pooltime assistant");
    Ok(0)
}

#[cfg(test)]
mod tests;
