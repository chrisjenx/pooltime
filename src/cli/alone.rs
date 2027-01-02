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

use anyhow::{ensure, Context};
use serde::{Deserialize, Serialize};
use serde_json::{json, Value};

use crate::claude_code::Profile;
use crate::config::{Config, FleetCfg, Paths};
use crate::fleet::agent::{
    self,
    mcp::{is_fleet_entry, FLEET_MCP_NAME},
    mcp_relay, peer_settings, peers, AgentConfig,
};
use crate::fleet::list::Running;
use crate::fleet::proto::capability;
use crate::fleet::server::auth::{valid_name, CodeTrust, FleetAuth, Role, JOIN_TTL};
use crate::fleet::server::{join_url, weights};
use crate::fleet::service::{self, Job};
use crate::fleet::view::client::{self as view_client, Client, ViewConfig};
use crate::fleet::view::model::wrap;
use crate::fleet::{ssh, tls};
use crate::fsutil::{Busy, FileLock, Patch, WriteOutcome};
use crate::service::{launchd, Backend, Env, Runner, SystemRunner};
use crate::supervisor::proto::live_state;

/// How long each of the two services may take until it answers.
const UP_WITHIN: Duration = Duration::from_secs(60);

/// How long `pooltime fleet off` asks an assistant to stop.
const STOPPED_WITHIN: Duration = Duration::from_secs(30);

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
#[derive(Clone, Copy, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(rename_all = "snake_case")]
enum Before {
    #[default]
    Missing,
    /// As Claude Code writes it: taking a key out again leaves the same bytes.
    Usual,
    /// The same, without `mcpServers`.
    Bare,
    /// Laid out otherwise: a copy is kept until it is off again ([`COPIES`]).
    Kept,
}

/// The copies of the profile's `settings.json` and `.claude.json`.
const COPIES: [&str; 2] = ["alone-settings.json", "alone-claude.json"];

/// What was turned on here (`fleet/alone.json`).
#[derive(Clone, Debug, Default, PartialEq, Eq, Serialize, Deserialize)]
#[serde(default)]
pub struct Record {
    pub is: Is,
    /// Its server's address, which tells what was made here from a fleet joined since.
    url: String,
    /// `CLAUDE_CONFIG_DIR`, when it was set.
    config_dir: Option<PathBuf>,
    /// The agent's service may be there.
    service: bool,
    /// `[fleet]` in `config.toml` was changed.
    server: bool,
    /// `settings.json` and `.claude.json`.
    files: Option<[Before; 2]>,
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

    /// Whether `agent.toml` and `view.toml` are of a fleet that was joined since: those stay as they are.
    fn joined_since(&self, fleet: &Path) -> anyhow::Result<Since> {
        let agent =
            AgentConfig::path(fleet).exists() && AgentConfig::load(fleet)?.server != self.url;
        let view = ViewConfig::path(fleet).exists() && ViewConfig::load(fleet)?.server != self.url;
        Ok(Since { agent, view })
    }
}

#[derive(Clone, Copy, Debug, PartialEq, Eq)]
struct Since {
    agent: bool,
    view: bool,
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

/// This Mac has something of a fleet that wasn't made here: that is its owner's, and stays as it is.
fn in_a_fleet(paths: &Paths, cfg: &FleetCfg, record: Option<&Record>, loaded: bool) -> bool {
    let fleet = paths.fleet_dir();
    let there = |f: &str| fleet.join(f).symlink_metadata().is_ok();
    let bare = FleetCfg {
        enabled: cfg.enabled,
        ..FleetCfg::default()
    };
    // What a view set while it was on stays in `[fleet]`, and is no other fleet.
    let other = match record {
        Some(_) => !cfg.bind.is_loopback(),
        None => there("fleet.db") || *cfg != bare,
    };
    there("agent.toml") || there("view.toml") || cfg.enabled || other || loaded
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

/// The profile's two files can be changed, and put back.
fn files_fit(profile: &Profile) -> Result<(), Stop> {
    for file in [&profile.settings_json, &profile.claude_json] {
        let fits = as_it_is(file).and_then(|(_, _, v)| {
            let its = v.as_ref().and_then(|v| v[SERVERS].get(FLEET_MCP_NAME));
            ensure!(
                its.is_none_or(is_fleet_entry),
                "{} has an MCP server of yours called {FLEET_MCP_NAME}",
                file.display()
            );
            Ok(())
        });
        if let Err(e) = fits {
            return stop(
                format!(
                    "The session list can't be added to Claude Code: {e:#}. Nothing was changed."
                ),
                "Correct that file, then run pooltime assistant again.",
            );
        }
    }
    Ok(())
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

    /// The cause in its own words, for whoever looks into it.
    fn why(&self, e: &anyhow::Error) {
        let cause: Vec<String> = e.chain().skip(1).map(ToString::to_string).collect();
        if !cause.is_empty() {
            self.grey(&format!("  ({})", cause.join(": ")));
        }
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
    "Undo it with: pooltime fleet off\nYour phone and other machines can be added later.";
const ASSISTANT: &str = "pooltime assistant";
const OFF: &str = "pooltime fleet off";

/// Turn the session list on, if this Mac has only the pool and its owner says yes. `dir`: where they are.
pub async fn offer(paths: &Paths, dir: &Path, ports: Option<Ports>) -> anyhow::Result<Next> {
    let fleet = paths.fleet_dir();
    let said = Said::new();
    let halfway = |r: &Record| match r.is {
        Is::Off => false,
        Is::Between => true,
        Is::On => !ViewConfig::path(&fleet).exists(),
    };
    let mut record = Record::load(&fleet)?;
    // Halfway, or something of it was taken away by hand: back to a start that is known.
    if record.as_ref().is_some_and(halfway) {
        if !std::io::stdin().is_terminal() {
            said.heed(
                "Turning the session list on or off stopped halfway.",
                FINISH,
            );
            return Ok(Next::Over(1));
        }
        let Some(_held) = hold(&fleet, &said, ASSISTANT)? else {
            return Ok(Next::Over(1));
        };
        // Whoever held it may have finished it.
        record = Record::load(&fleet)?;
        if record.as_ref().is_some_and(halfway) {
            println!("Turning the session list on or off stopped halfway. Taking back what is left of it…");
            if let Err(e) = undo(paths).await {
                said.heed("Not all of it could be undone.", FINISH);
                said.why(&e);
                return Ok(Next::Over(1));
            }
            println!();
            record = Record::load(&fleet)?;
        }
    }
    if ViewConfig::path(&fleet).exists() {
        return Ok(Next::Open { now: false });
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
    let ours = pool_is_ours(&env, &SystemRunner);
    if !ours && super::client::remote_pool_in_use(paths).is_some() {
        // A pool of its own is the last thing it needs.
        return Ok(Next::NotHere);
    }
    let fits = match ours {
        false => stop(
            "pooltime doesn't run as a background service here, and the session list runs with it. Nothing \
             was changed.",
            "Start it: pooltime service install, then run pooltime assistant again.",
        ),
        true => match ports_free(ports).and_then(|()| files_fit(&new.profile(&env.home))) {
            Ok(()) => claude_fits().await,
            no => no,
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
    for l in UNDO.lines() {
        said.grey(l);
    }
    println!();
    if !std::io::stdin().is_terminal() {
        println!("Nothing was changed: run it in a terminal to say yes.");
        return Ok(Next::Over(1));
    }
    if !asks("Turn it on?", true).await? {
        println!("Nothing was changed.");
        return Ok(Next::Over(1));
    }
    let Some(_held) = hold(&fleet, &said, ASSISTANT)? else {
        return Ok(Next::Over(1));
    };
    // Another one may have turned it on while this one asked.
    let record = Record::load(&fleet)?;
    if record.as_ref().is_some_and(|r| r.is != Is::Off) {
        said.heed(
            "It was turned on in another window meanwhile.",
            "Run pooltime assistant again to open it.",
        );
        return Ok(Next::Over(1));
    }
    // Or this Mac joined a fleet: that one's files would be written over.
    let cfg = Config::load_file(paths)?;
    let loaded = service_loaded(&env, &SystemRunner);
    if in_a_fleet(paths, &cfg.fleet, record.as_ref(), loaded) {
        return Ok(Next::NotHere);
    }
    // Heard from here on, also while a step blocks.
    let mut stops = stops()?;
    said.meanwhile("Turning it on. This can take a minute…");
    let [int, term, hup] = &mut stops;
    let went = tokio::select! {
        biased;
        _ = int.recv() => Err(anyhow::anyhow!("it was stopped")),
        _ = term.recv() => Err(anyhow::anyhow!("it was stopped")),
        _ = hup.recv() => Err(anyhow::anyhow!("it was stopped")),
        went = turn_on(paths, &env, new, ports, dir) => went,
    };
    let Err(e) = went else {
        said.over();
        return Ok(Next::Open { now: true });
    };
    // Before a word is said: the terminal may be gone.
    let back = undo(paths).await;
    said.over();
    let (rest, todo) = match &back {
        Ok(()) => (
            "All of it was undone, and your pool runs as before.",
            "To try again: pooltime assistant",
        ),
        Err(_) => ("Not all of it could be undone.", FINISH),
    };
    said.heed(&format!("It didn't turn on: {e}.\n{rest}"), todo);
    said.why(&e);
    if let Err(e) = &back {
        said.grey(&format!("  ({e:#})"));
    }
    Ok(Next::Over(1))
}

/// Ctrl+C, being told to stop, and a closed terminal.
fn stops() -> std::io::Result<[tokio::signal::unix::Signal; 3]> {
    use tokio::signal::unix::{signal, SignalKind};
    Ok([
        signal(SignalKind::interrupt())?,
        signal(SignalKind::terminate())?,
        signal(SignalKind::hangup())?,
    ])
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
fn hold(fleet: &Path, said: &Said, command: &str) -> anyhow::Result<Option<FileLock>> {
    tls::create_private_dir(fleet)?;
    let lock = FileLock::try_acquire(&fleet.join("alone.lock"))?;
    if lock.is_none() {
        said.heed(
            "Another pooltime is turning the session list on or off right now.",
            &format!("Wait a minute, then run {command} again."),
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
    let machine = machine_name(&crate::plugins::source::local::short_hostname());
    let view = format!("{machine}-view");
    let files = [
        as_it_is(&profile.settings_json)?,
        as_it_is(&profile.claude_json)?,
    ];
    record.is = Is::Between;
    record.url = join_url("127.0.0.1", server);
    record.files = Some([files[0].0, files[1].0]);
    record.server = true;
    record.save(&fleet)?;
    for ((before, bytes, _), copy) in files.iter().zip(COPIES) {
        let copy = fleet.join(copy);
        // Never through a link that lies there.
        remove(&copy)?;
        if *before == Before::Kept {
            crate::fsutil::atomic_write(&copy, bytes, 0o600)
                .context("a copy of your Claude Code settings could not be kept")?;
        }
    }

    weights::rewrite(paths, |text| switch_on(text, server))
        .context("config.toml could not be changed")?;
    restart_pool(env).context("pooltime could not restart with the session list")?;
    let addr = SocketAddr::from((Ipv4Addr::LOCALHOST, server));
    let up = async || tokio::net::TcpStream::connect(addr).await.ok();
    until(UP_WITHIN, up)
        .await
        .context("the session list didn't answer within a minute")?;

    let material = tls::load_or_create(&fleet.join("tls"), None)?;
    let auth = FleetAuth::open(&fleet.join("fleet.db"))?;
    let code = |role, name: &str| {
        let trust = CodeTrust::Pinned(&material.fingerprint);
        auth.create_join_code(role, name, JOIN_TTL, &record.url, trust)
    };
    let joins = "this Mac could not connect to its session list";
    agent::join(&fleet, &code(Role::Machine, &machine)?)
        .await
        .context(joins)?;
    view_client::join(&fleet, &code(Role::Admin, &view)?)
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
            Some(v[SERVERS][FLEET_MCP_NAME]["url"] == url)
        };
        (told() == Some(true) && tools_answer(&fleet, &url).await).then_some(())
    };
    until(UP_WITHIN, tools)
        .await
        .context("your Claude Code sessions could not reach the new tools")?;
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
async fn tools_answer(fleet: &Path, url: &str) -> bool {
    let Ok(key) = mcp_relay::local_key(fleet) else {
        return false;
    };
    let Ok(http) = reqwest::Client::builder().no_proxy().build() else {
        return false;
    };
    let ping = json!({"jsonrpc": "2.0", "id": 1, "method": "ping"}).to_string();
    let sent = http
        .post(url)
        .bearer_auth(key)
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
    let table = doc.entry("fleet").or_insert_with(|| {
        let mut t = Table::new();
        if !text.is_empty() {
            t.decor_mut().set_prefix("\n");
        }
        Item::Table(t)
    });
    let table = table.as_table_like_mut().context("fleet is not a table")?;
    table.insert("enabled", value(true));
    table.insert("bind", value("127.0.0.1"));
    table.remove("port");
    if port != FleetCfg::default().port {
        table.insert("port", value(i64::from(port)));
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

/// What `file` is now, so that it can be put back to the byte: its bytes, and what they say.
fn as_it_is(file: &Path) -> anyhow::Result<(Before, Vec<u8>, Option<Value>)> {
    let bytes = match std::fs::read(file) {
        Ok(b) => b,
        Err(e) if e.kind() == std::io::ErrorKind::NotFound => {
            return Ok((Before::Missing, Vec::new(), None))
        }
        Err(e) => return Err(e).with_context(|| format!("read {}", file.display())),
    };
    let v: Value = serde_json::from_slice(&bytes)
        .with_context(|| format!("{} is not valid JSON", file.display()))?;
    ensure!(v.is_object(), "{} is not a JSON object", file.display());
    let mut usual = serde_json::to_vec_pretty(&v)?;
    usual.push(b'\n');
    let before = match (usual == bytes, v.get(SERVERS).is_some()) {
        (false, _) => Before::Kept,
        (true, true) => Before::Usual,
        (true, false) => Before::Bare,
    };
    Ok((before, bytes, Some(v)))
}

const SERVERS: &str = "mcpServers";

/// Put `file` back to the byte, if nobody else changed anything in it since; else take out only what
/// pooltime's entry left. `copy`: where one was kept.
fn as_it_was(file: &Path, before: Before, copy: &Path) -> anyhow::Result<()> {
    let kept = match before {
        Before::Usual => return Ok(()),
        Before::Missing | Before::Bare => None,
        Before::Kept => match crate::fsutil::read_own_file(copy) {
            Ok(b) => Some(b),
            // Put back by an earlier try.
            Err(e) if e.kind() == std::io::ErrorKind::NotFound => return Ok(()),
            Err(e) => return Err(e).context("read the copy kept of it"),
        },
    };
    let was: Value = match &kept {
        Some(b) => serde_json::from_str(b)?,
        None => json!({}),
    };
    let like = |now: &[u8]| serde_json::from_slice::<Value>(now).is_ok_and(|v| same(&v, &was));
    let changing = || anyhow::anyhow!("{} kept changing", file.display());
    if let Some(b) = &kept {
        // Claude Code may write it at the same moment.
        let out = crate::fsutil::guarded_patch(file, 0o600, 5, Busy::WRITE, |now| {
            Ok(match now {
                Some(now) if like(now) => Patch::Write(b.clone().into_bytes()),
                _ => Patch::Unchanged,
            })
        })?;
        ensure!(!matches!(out, WriteOutcome::GaveUp), changing());
    }
    if before == Before::Missing {
        let look = || std::fs::read(file).ok().filter(|b| like(b));
        if look().is_some_and(|b| look() == Some(b)) {
            remove(file)?;
        }
    }
    if was.get(SERVERS).is_none() && file.exists() {
        let out =
            crate::claude_code::patch_json_keys(file, 0o600, &[SERVERS], Busy::WRITE, |top| {
                let empty = top.get(SERVERS).is_some_and(|m| *m == json!({}));
                empty && top.shift_remove(SERVERS).is_some()
            })?;
        ensure!(!matches!(out, WriteOutcome::GaveUp), changing());
    }
    remove(copy)
}

/// The same, but for an empty `mcpServers` that taking the last one out leaves.
fn same(a: &Value, b: &Value) -> bool {
    let bare = |v: &Value| {
        let mut v = v.clone();
        if let Some(o) = v.as_object_mut() {
            if o.get(SERVERS).is_some_and(|m| *m == json!({})) {
                o.shift_remove(SERVERS);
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

/// Take back what the record says was turned on. Each step can be done again, so what stopped halfway is
/// finished by another try; the tokens stop working also when a step before them fails.
async fn undo(paths: &Paths) -> anyhow::Result<()> {
    let fleet = paths.fleet_dir();
    // It failed before anything was changed.
    let Some(mut record) = Record::load(&fleet)?.filter(|r| r.is != Is::Off) else {
        return Ok(());
    };
    record.is = Is::Between;
    record.save(&fleet)?;
    let env = Env::from_process(paths)?;
    let since = record.joined_since(&fleet);
    let agent = match &since {
        Ok(s) if s.agent => Ok(()),
        // One that can't be read may be another fleet's.
        Ok(_) => agent_gone(paths, &env, &mut record).await,
        Err(_) => Ok(()),
    };
    if fleet.join("fleet.db").exists() {
        FleetAuth::open(&fleet.join("fleet.db"))?.revoke_all()?;
    }
    let since = since?;
    agent?;
    if record.server {
        weights::rewrite(paths, switch_off).context("config.toml could not be changed")?;
        // One that doesn't run reads it when it starts.
        if live_state(paths).is_some() {
            restart_pool(&env).context("the pool still has the list's server")?;
        }
        record.server = false;
        record.save(&fleet)?;
    }
    for copy in COPIES {
        remove(&fleet.join(copy))?;
    }
    for (theirs, file) in [
        (since.agent, "agent.toml"),
        (since.agent, "agent-server.pem"),
        (since.agent, mcp_relay::KEY_FILE),
        (since.view, "view.toml"),
        (since.view, "view-server.pem"),
    ] {
        if !theirs {
            remove(&fleet.join(file))?;
        }
    }
    record.is = Is::Off;
    record.files = None;
    record.save(&fleet)
}

/// The agent's service, and then what it wrote into the profile while it ran.
async fn agent_gone(paths: &Paths, env: &Env, record: &mut Record) -> anyhow::Result<()> {
    let fleet = paths.fleet_dir();
    let profile = record.profile(&env.home);
    let job = Job::new(service::Role::Agent);
    // Its label is there once for each user, and another pooltime home may have it by now.
    if record.service && service::runs_from(&job, env) {
        service::uninstall(&job, paths, service::Options::default())
            .context("its background service could not be removed")?;
        let gone = async || (!service::runs_from(&job, env)).then_some(());
        until(UP_WITHIN, gone)
            .await
            .context("its background service still runs")?;
    }
    record.service = false;
    record.save(&fleet)?;
    if AgentConfig::path(&fleet).exists() {
        let tools = "the tools are still in Claude Code";
        let cfg = AgentConfig::load(&fleet)?;
        let (_, all) = super::agent::restore_held(&fleet, &cfg, false).await?;
        ensure!(
            all,
            "an MCP sign-in is not back in Claude Code yet: pooltime agent mcp adopt --restore"
        );
        agent::inference::restore_direct(&cfg, record.config_dir.clone(), Some(&paths.home));
        super::agent::unbroker_all(&fleet).context(tools)?;
        let left = agent::mcp::load_fleet(&fleet, &profile.id).written;
        ensure!(left.is_none(), "{tools}");
        // An agent that was killed may have written it without a note of it.
        let url = tools_url(&cfg, &profile.id);
        if profile.claude_json.exists() {
            crate::claude_code::patch_json_keys(
                &profile.claude_json,
                0o600,
                &[SERVERS],
                Busy::WRITE,
                |top| {
                    let all = top.get_mut(SERVERS).and_then(Value::as_object_mut);
                    all.is_some_and(|all| {
                        let its = all.get(FLEET_MCP_NAME);
                        its.is_some_and(|v| is_fleet_entry(v) && v["url"] == url)
                            && all.shift_remove(FLEET_MCP_NAME).is_some()
                    })
                },
            )?;
        }
        // One that was removed by hand comes back with the next yes.
        agent::mcp::forget_fleet(&fleet, &profile.id)?;
    }
    let state = fleet.join(format!("peer-settings-{}.json", profile.id));
    peer_settings::apply(&profile.settings_json, &state, false)?;
    let files = [&profile.settings_json, &profile.claude_json];
    for ((file, before), copy) in files
        .iter()
        .zip(record.files.into_iter().flatten())
        .zip(COPIES)
    {
        as_it_was(file, before, &fleet.join(copy))?;
    }
    Ok(())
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
    let on_here = || Ok::<_, anyhow::Error>(Record::load(&fleet)?.filter(|r| r.is != Is::Off));
    let _held = match on_here()? {
        Some(_) => match hold(&fleet, &said, OFF)? {
            None => return Ok(1),
            held => held,
        },
        None => None,
    };
    // Read again: whoever held it may have changed it.
    let Some(record) = on_here()? else {
        println!("Nothing to turn off: pooltime assistant didn't turn the session list on here.");
        if AgentConfig::path(&fleet).exists() || ViewConfig::path(&fleet).exists() {
            said.grey(
                "This machine is part of a fleet that was set up otherwise; it stays as it is.",
            );
        }
        return Ok(1);
    };
    let env = Env::from_process(paths)?;
    // One that can't be read is touched by nothing, and [`undo`] says so once the tokens are revoked.
    let known = record.joined_since(&fleet);
    let since = *known.as_ref().unwrap_or(&Since {
        agent: true,
        view: true,
    });
    let view = ViewConfig::load(&fleet).ok().filter(|_| !since.view);
    let its = match AgentConfig::load(&fleet).ok().filter(|_| !since.agent) {
        Some(c) => vec![c.machine],
        None => Vec::new(),
    };
    let its: Vec<String> = its
        .into_iter()
        .chain(view.iter().map(|v| v.name.clone()))
        .collect();
    let client = view.and_then(|c| Client::new(&c).ok());
    let mut on = Vec::new();
    let mut unread = false;
    if record.is == Is::On {
        let lists = match &client {
            Some(c) => tokio::time::timeout(Duration::from_secs(10), c.lists()).await,
            None => Ok(Err(anyhow::anyhow!("no view"))),
        };
        match lists {
            Ok(Ok(l)) => on = l,
            _ => unread = true,
        }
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
        others.retain(|n| !its.contains(n));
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
    if known.is_ok() && (since.agent || since.view) {
        println!("This Mac joined another fleet since. What belongs to that stays as it is.\n");
    }
    if unread {
        said.heed(
            "The session list doesn't answer, so an assistant's session may go on.",
            "See them with: claude agents",
        );
        println!();
    }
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
    said.meanwhile("Turning it off…");
    // While the agent still runs: it stops each of them, so that none goes on with nobody to ask.
    for (h, name) in on.iter().zip(&names) {
        let c = client.as_ref().expect("the lists came from it");
        let mut went = None;
        // The server may be seeing to it just now, as right after its page was approved.
        let stopped = async || {
            went = match c.assistant_turn(&h.id, Running::Off).await {
                Ok(waits) => waits,
                Err(e) => Some(format!("{e:#}")),
            };
            went.is_none().then_some(())
        };
        until(STOPPED_WITHIN, stopped).await;
        if let Some(why) = went {
            said.over();
            said.heed(
                &format!("The assistant for {name} could not be stopped ({why})."),
                "Its session may still be open: see claude agents.",
            );
        }
    }
    let gone = undo(paths).await;
    said.over();
    if let Err(e) = gone {
        said.heed("Not all of it is off.", "Try again: pooltime fleet off");
        said.grey(&format!("  ({e:#})"));
        return Ok(1);
    }
    said.done("off. Your pool runs as before.");
    said.grey("Turn it on again with: pooltime assistant");
    Ok(0)
}

#[cfg(test)]
mod tests;
