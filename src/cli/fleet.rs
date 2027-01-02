//! `pooltime fleet`: manage the fleet from a joined admin view. `onboard` sets a machine up as
//! an agent over SSH ([`crate::fleet::onboard`]).

use std::time::Duration;

use clap::{Args, Subcommand};

use crate::config::Paths;
use crate::fleet::onboard::{self, FleetApi, Outcome, Plan, SetupScript, Ssh};
use crate::fleet::proto::{FleetSession, MachineInfo, PromptCount, Snapshot};
use crate::fleet::retry::refused;
use crate::fleet::server::moves::MoveRecord;
use crate::fleet::setup::{self, SetupOptions};
use crate::fleet::tls::Trust;
use crate::fleet::view::client::{Client, ViewConfig};
use crate::fleet::view::model::{respawn_words, step_words};

#[derive(Debug, Subcommand)]
pub enum FleetCmd {
    /// Set a machine up as a fleet agent over SSH, in one go: make it a join code, then run the
    /// fleet's setup script there (the one `pooltime server add-machine` prints a one-liner
    /// for): it installs pooltime and Claude Code, joins, configures the agent and clones its
    /// repos, installs its service and lists what is left to do at the console. Safe to run
    /// again: the script checks before each step.
    Onboard(OnboardArgs),
    /// Update the whole fleet to the newest release (or the fleet's pin): the fleet server's
    /// host first (a release tarball install updates itself, moving the pool without closing its
    /// port), then every machine's agent at once, without waiting for session turns (sessions
    /// keep running). Follows each machine until it is there. Needs a joined admin view.
    Update(UpdateArgs),
    /// Move a session to another machine, its transcript, work and schedules with it, and
    /// follow the move until it is done (or `--abort` one before it is committed). Any joined
    /// view may.
    Move(MoveArgs),
    /// Restart a session on its machine's installed Claude Code (or, with `--all`, every session
    /// still on an older one). A busy session is restarted when its work ends. Machines do this
    /// for idle sessions by themselves; this is for sooner. Any joined view may.
    Respawn(RespawnArgs),
    /// Call a joined machine something else. Its sessions, their pins, tags and schedules, its
    /// settings and its sign-in stay; nothing runs on the machine by hand. Refused while a
    /// session moves to or from it. Needs a joined admin view.
    RenameMachine {
        /// The machine's name now.
        machine: String,
        /// Its new one.
        name: String,
    },
    /// Which kinds of permission prompts came up in each project, how often, and how often you
    /// allowed or denied them from a view. Counted are the tool, bare words and option names,
    /// never a value. Any joined view may.
    Prompts(PromptsArgs),
    /// Turn off the session list that `pooltime assistant` turned on for this one Mac, and its
    /// assistants: the agent's service, the fleet server in the pool and what they put into Claude
    /// Code go; the pool, your sessions and the assistants' lists stay. Does nothing to a fleet that
    /// was set up otherwise.
    Off {
        /// Without asking.
        #[arg(long, short)]
        yes: bool,
    },
}

#[derive(Debug, Args)]
pub struct PromptsArgs {
    /// Only this project, as the list names it (`owner/repo`), and what is in folders of it.
    #[arg(long)]
    pub project: Option<String>,
    /// As JSON.
    #[arg(long)]
    pub json: bool,
}

#[derive(Debug, Args)]
pub struct RespawnArgs {
    /// The session: its id, the start of its id, or its name.
    #[arg(required_unless_present = "all")]
    pub session: Option<String>,
    /// Every running session on an older Claude Code than its machine has installed.
    #[arg(long, conflicts_with = "session")]
    pub all: bool,
}

#[derive(Debug, Args)]
pub struct MoveArgs {
    /// The session: its id, the start of its id, or its name. With `--abort`, also the move's
    /// id (`m` and 16 hex digits), for a move whose session row is gone (its source offline).
    pub session: String,
    /// Where to: a machine's name, `@remote` or `@local` (the least loaded machine there).
    /// Left out: the machine the fleet picks by load, as for a new session.
    #[arg(conflicts_with = "abort")]
    pub to: Option<String>,
    /// Skip the wind-down: stop whatever is running now, with no handover. Also lets a
    /// machine with an older Claude Code take it.
    #[arg(long, conflicts_with = "abort")]
    pub force: bool,
    /// Give up the session's move instead (until it is committed); it stays where it was.
    #[arg(long)]
    pub abort: bool,
    /// Only check whether the move can go ahead (the checkout here; the repo, where the session
    /// would go, free disk, git and Claude Code there) and print what was found. Nothing is
    /// moved; exits non-zero when the move couldn't go ahead.
    #[arg(long, conflicts_with = "abort")]
    pub check: bool,
}

#[derive(Debug, Args)]
pub struct UpdateArgs {
    /// Only say what would happen; change nothing.
    #[arg(long)]
    pub check: bool,
    /// Ask, print the server's answer and return without following the machines.
    #[arg(long)]
    pub no_wait: bool,
}

#[derive(Debug, Args)]
pub struct OnboardArgs {
    /// `[user@]host` to reach the machine with your ssh (keys or agent, no password); it is also
    /// its ssh target, which views use only while the machine runs an older pooltime.
    pub target: String,
    /// The machine's name in the fleet (default: TARGET's host up to the first dot).
    #[arg(long)]
    pub name: Option<String>,
    /// Placement role (skipped, with a note, while the machine's pooltime lacks it).
    #[arg(long, value_parser = ["heavy", "light"])]
    pub role: Option<String>,
    /// Sessions the machine takes at once (skipped, with a note, while its pooltime lacks it).
    #[arg(long, value_name = "N")]
    pub capacity: Option<u32>,
    /// A repo to clone into ~/git/NAME and offer (repeatable; replaces the agent's repo list).
    #[arg(long = "repo", value_name = "NAME=GIT_URL", value_parser = setup::parse_repo)]
    pub repos: Vec<setup::RepoSpec>,
    /// The Claude Code profile (settings dir) the agent serves. A folder in your home here
    /// means the same folder in the machine's home (`~/.claude-personal` stays
    /// `~/.claude-personal`). Default: the one this shell uses (`CLAUDE_CONFIG_DIR`), else
    /// ~/.claude-personal: the same profile id groups the machine's sessions with the fleet's.
    #[arg(long, value_name = "DIR")]
    pub profile: Option<String>,
    /// Run the agent in the user's login session (for iOS simulators and Android emulators)
    /// instead of as a headless daemon; needs automatic login to survive a restart.
    #[arg(long)]
    pub gui: bool,
    /// Leave config sync off (by default every machine but a `light` one syncs the fleet's
    /// Claude settings, memory and MCP servers through the fleet server).
    #[arg(long)]
    pub no_share: bool,
    /// Leave the fleet's secrets off, without asking: its Bitwarden login (`fleet_login = false`
    /// in agent.toml) and its secrets in the profile the machine serves. By default setup on a
    /// Mac asks.
    #[arg(long)]
    pub no_secrets: bool,
    /// Check, and print the setup script that would run (without its join code); change
    /// nothing.
    #[arg(long)]
    pub dry_run: bool,
    /// The fleet server URL the machine reaches (default: the server's join URL, or under
    /// system trust this view's).
    #[arg(long, value_name = "URL")]
    pub server_url: Option<String>,
}

async fn prompts(paths: &Paths, args: PromptsArgs) -> anyhow::Result<i32> {
    let client = Client::new(&ViewConfig::load(&paths.fleet_dir())?)?;
    let mut all = client
        .prompt_counts()
        .await
        .map_err(|e| match refused(&e) {
            Some(r) if r.status.as_u16() == 404 => {
                anyhow::anyhow!(
                    "the fleet server is too old to count permission prompts: update it"
                )
            }
            _ => e,
        })?;
    if let Some(p) = &args.project {
        let (p, below) = (p.to_lowercase(), format!("{}/", p.to_lowercase()));
        let its = |of: &str| of == p || of.starts_with(&below);
        all.counts.retain(|c| its(&c.project.to_lowercase()));
    }
    match args.json {
        true => println!("{}", serde_json::to_string_pretty(&all)?),
        false => print!("{}", prompts_text(&all.counts)),
    }
    Ok(0)
}

/// The counts as they are printed, by project.
fn prompts_text(all: &[PromptCount]) -> String {
    if all.is_empty() {
        return "No permission prompt was counted yet.\n".into();
    }
    let mut out = String::new();
    let mut project = None;
    for c in all {
        if project != Some(&c.project) {
            let gap = if project.is_some() { "\n" } else { "" };
            out += &format!("{gap}{}\n  asked  allowed  denied\n", c.project);
            project = Some(&c.project);
        }
        let words = c.kind.words.join(if c.kind.several() { "; " } else { " " });
        let what = format!("{} {words}", c.kind.tool);
        out += &format!(
            "  {:>5}  {:>7}  {:>6}  {}\n",
            c.asked,
            c.allowed,
            c.denied,
            what.trim_end()
        );
        if !c.kind.why.is_empty() {
            let why: Vec<_> = c.kind.why.iter().map(|w| w.says()).collect();
            out += &format!("{:26}no kind: {}\n", "", why.join(", "));
        }
    }
    out + "\nAllowed and denied are answers from a view. The rest was answered in the session, or not at all.\n"
}

/// The machine name `target` suggests: its host, up to the first dot (an IP address whole).
pub fn default_name(target: &str) -> String {
    let host = target.rsplit_once('@').map_or(target, |(_, h)| h);
    if host.parse::<std::net::IpAddr>().is_ok() {
        return host.to_owned();
    }
    host.split('.').next().unwrap_or(host).to_owned()
}

/// The profile folder the machine's agent serves: `--profile` if given, else this shell's
/// `CLAUDE_CONFIG_DIR` (unset or empty: none, so the setup script's default), as the same path
/// in the machine's home when it is in this one ([`onboard::remote_profile`]).
pub fn profile_for(
    flag: Option<&str>,
    env: Option<&str>,
    home: &std::path::Path,
) -> Option<String> {
    flag.or(env.filter(|d| !d.is_empty()))
        .map(|d| onboard::remote_profile(d, home))
}

/// The fleet server through this view's token.
struct ViewApi {
    client: Client,
    view: String,
    url: Option<String>,
    system: bool,
}

impl ViewApi {
    /// Say what a refusal means for onboarding.
    fn explain(&self, e: anyhow::Error) -> anyhow::Error {
        let Some(r) = refused(&e) else { return e };
        let view = &self.view;
        match r.status.as_u16() {
            401 => anyhow::anyhow!(
                "the fleet server doesn't know this view's token (revoked?): join again with `pooltime view join CODE`"
            ),
            403 => anyhow::anyhow!(
                "this view ({view}) isn't an admin of the fleet server: there, `pooltime server promote {view}` (or join with `pooltime server add-view NAME --admin`)"
            ),
            404 => anyhow::anyhow!(
                "the fleet server is too old to make join codes for onboarding: update pooltime there"
            ),
            _ => anyhow::anyhow!("the fleet server refused: {}", r.message),
        }
    }
}

impl FleetApi for ViewApi {
    async fn check(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<String> {
        self.client
            .machine_join_code(name, true, self.url.as_deref(), self.system, opts)
            .await
            .map(|a| a.url)
            .map_err(|e| self.explain(e))
    }

    async fn setup_script(&self, name: &str, opts: &SetupOptions) -> anyhow::Result<SetupScript> {
        let answer = self
            .client
            .machine_join_code(name, false, self.url.as_deref(), self.system, opts)
            .await
            .map_err(|e| self.explain(e))?;
        let path = answer.script_path.ok_or_else(|| {
            anyhow::anyhow!("the fleet server makes no setup scripts: update pooltime there")
        })?;
        Ok(SetupScript(self.client.setup_script(&path).await?))
    }

    async fn machines(&self) -> anyhow::Result<Vec<MachineInfo>> {
        Ok(self.client.snapshot().await?.machines)
    }
}

pub async fn run(paths: &Paths, cmd: FleetCmd) -> anyhow::Result<i32> {
    match cmd {
        FleetCmd::Update(args) => update(paths, args).await,
        FleetCmd::Move(args) => move_session(paths, args).await,
        FleetCmd::Respawn(args) => respawn(paths, args).await,
        FleetCmd::RenameMachine { machine, name } => rename_machine(paths, &machine, &name).await,
        FleetCmd::Prompts(args) => prompts(paths, args).await,
        FleetCmd::Off { yes } => super::alone::off(paths, yes).await,
        FleetCmd::Onboard(args) => {
            let cfg = ViewConfig::load(&paths.fleet_dir())?;
            let system = cfg.trust == Trust::System;
            // Under system trust the server can't pin itself: the machine reaches the URL this
            // view does, unless told otherwise.
            let url = args
                .server_url
                .clone()
                .or_else(|| system.then(|| cfg.server.clone()));
            let api = ViewApi {
                client: Client::new(&cfg)?,
                view: cfg.name.clone(),
                url,
                system,
            };
            let home = crate::config::home_dir().unwrap_or_default();
            let env_profile = std::env::var("CLAUDE_CONFIG_DIR").ok();
            let profile = profile_for(args.profile.as_deref(), env_profile.as_deref(), &home);
            let plan = Plan {
                name: args.name.unwrap_or_else(|| default_name(&args.target)),
                opts: SetupOptions {
                    role: args.role,
                    capacity: args.capacity,
                    repos: args.repos,
                    profile,
                    gui: args.gui,
                    ssh: Some(args.target.clone()),
                    no_share: args.no_share,
                    no_secrets: args.no_secrets,
                },
                target: args.target,
                dry_run: args.dry_run,
                verify_wait: Duration::from_secs(120),
                verify_every: Duration::from_secs(3),
            };
            plan.validate()?;
            let from = if args.profile.is_some() {
                ""
            } else if plan.opts.profile.is_some() {
                " (this shell's CLAUDE_CONFIG_DIR)"
            } else {
                " (the fleet's default)"
            };
            println!(
                "onboarding {} as {}, profile {}{from}; the setup {}",
                plan.target,
                plan.name,
                plan.opts.profile(),
                plan.opts.sync_summary()
            );
            let mut remote = Ssh::new(&plan.target)?;
            let outcome = onboard::onboard(&plan, &mut remote, &api, &mut |line| {
                println!("{line}");
            })
            .await?;
            Ok(match outcome {
                Outcome::Done => {
                    if !plan.dry_run {
                        println!("\n{} is onboarded.", plan.name);
                        // This machine's ~/.ssh/config and profiles are left alone: only an
                        // explicit `pooltime ssh setup` here changes them.
                        println!(
                            "To ssh to it from here: pooltime ssh setup (adds an Include line to \
                             ~/.ssh/config and the classifier rules to the profiles served here)"
                        );
                    }
                    0
                }
                Outcome::Stopped => {
                    println!("\nstopped: do what the ! says, then run the same command again; it carries on from there.");
                    1
                }
            })
        }
    }
}

/// `text`'s sentences one per line, indented under the line that introduces them.
fn indented(text: &str) -> String {
    text.split(". ")
        .map(|l| format!("  {}", l.trim().trim_end_matches('.')))
        .collect::<Vec<_>>()
        .join("\n")
}

/// `pooltime fleet update`.
async fn update(paths: &Paths, args: UpdateArgs) -> anyhow::Result<i32> {
    use super::fleet_update::{Machine, Server, Watch, GIVE_UP, POLL_EVERY, UNREACHABLE_FOR};
    use std::collections::BTreeMap;
    use std::time::Instant;
    let cfg = ViewConfig::load(&paths.fleet_dir())?;
    let client = Client::new(&cfg)?;
    // The machines to follow: those listed now (the list is empty for a while after the
    // server restarts).
    let before = client.snapshot().await?;
    let mut names: Vec<String> = before.machines.iter().map(|m| m.name.clone()).collect();
    names.sort();
    let answer = match client.update_fleet(args.check).await {
        Ok(a) => a,
        Err(e) => {
            let Some(r) = refused(&e) else { return Err(e) };
            match r.status.as_u16() {
                404 => {
                    let v = client.server_version().await.ok().flatten();
                    println!(
                        "the fleet server runs {}, which can't be updated from here: on its host, \
                         run `pooltime server self-update` once (from then on, `pooltime fleet \
                         update` does it)",
                        v.as_deref().unwrap_or("an older pooltime")
                    );
                }
                403 => println!(
                    "this view ({}) isn't an admin of the fleet server: there, `pooltime server promote {}`",
                    cfg.name, cfg.name
                ),
                _ => println!("the fleet server refused: {}", r.message),
            }
            return Ok(1);
        }
    };
    let action = answer.action.as_deref().unwrap_or("");
    let target = answer.target.as_deref().unwrap_or("?");
    let said = match action {
        "current" => format!("server: {} is the newest ({target})", answer.running),
        "updating" => format!("server: {} → {target}", answer.running),
        "restarting" => format!(
            "server: {target} is installed but {} runs: restarting onto it",
            answer.running
        ),
        _ => format!(
            "server: {} stays on it ({action}):\n{}",
            answer.running,
            indented(answer.reason.as_deref().unwrap_or(""))
        ),
    };
    let server_moves = matches!(action, "updating" | "restarting");
    let asked = args.check || answer.nudge_ms.is_some();
    let cut = Watch::new(Vec::new(), answer.nudge_ms.unwrap_or(0), server_moves)
        .ssh_cut(&answer, &before)
        .filter(|_| asked);
    if args.check {
        println!(
            "{said}{}",
            if action == "updating" || action == "restarting" {
                " (would)"
            } else {
                ""
            }
        );
        let names = match names.is_empty() {
            true => "none listed now".to_owned(),
            false => names.join(", "),
        };
        println!("machines: {names}");
        if let Some(cut) = cut {
            println!("{cut} (would)");
        }
        return Ok(0);
    }
    println!("{said}");
    let Some(since) = answer.nudge_ms else {
        return Ok(1);
    };
    println!(
        "{}",
        if answer.rollout.is_some() {
            "machines update now, one at a time"
        } else {
            "every machine's agent was asked to update now"
        }
    );
    if let Some(cut) = cut {
        println!("{cut}");
    }
    if args.no_wait {
        return Ok(0);
    }
    let mut watch = Watch::new(names, since, server_moves);
    let online = before.machines.iter().filter(|m| m.online);
    watch.online = online.map(|m| m.name.clone()).collect();
    let mut moved = Instant::now();
    let mut progress = super::fleet_update::Progress::default();
    let mut last_ok = Instant::now();
    let mut shown: BTreeMap<String, String> = BTreeMap::new();
    let mut said_down = false;
    let mut show = |key: &str, line: &str| {
        if shown.get(key).map(String::as_str) != Some(line) {
            println!("{line}");
            shown.insert(key.to_owned(), line.to_owned());
        }
    };
    loop {
        tokio::time::sleep(POLL_EVERY).await;
        let polled = async {
            let st = client.server_update().await?;
            let snap = client.snapshot().await?;
            anyhow::Ok((st, snap))
        }
        .await;
        let (st, snap) = match polled {
            Ok(x) => {
                last_ok = Instant::now();
                said_down = false;
                x
            }
            Err(_) if last_ok.elapsed() < UNREACHABLE_FOR => {
                if !said_down {
                    println!("server restarting…");
                    said_down = true;
                }
                continue;
            }
            Err(e) => {
                println!("the fleet server has been unreachable for {UNREACHABLE_FOR:?}: {e:#}");
                return Ok(1);
            }
        };
        let server = watch.server(&st);
        match &server {
            Server::Waiting(l) | Server::Done(l) | Server::Failed(l) => {
                show("", l);
            }
        }
        let goal = watch.agents_target(&st);
        let machines = watch.machines(
            goal.as_ref(),
            &snap.machines,
            st.rollout.as_ref(),
            Instant::now(),
        );
        for (name, m) in &machines {
            show(name, m.line());
        }
        let server_done = !matches!(server, Server::Waiting(_));
        let line = match &server {
            Server::Waiting(l) | Server::Done(l) | Server::Failed(l) => l.as_str(),
        };
        if progress.seen(machines.iter().map(|(_, m)| m.line()).chain([line])) {
            moved = Instant::now();
        }
        let all = machines.iter().all(|(_, m)| m.finished());
        if server_done && all {
            let machine_failed = machines
                .iter()
                .any(|(_, m)| matches!(m, Machine::Failed(_)));
            let failed = machine_failed || matches!(server, Server::Failed(_));
            // Machines that follow the server stop at the version it still runs.
            let held = goal.is_some()
                && goal
                    != st
                        .target
                        .as_deref()
                        .and_then(crate::version::Version::parse);
            let end = match (&server, machine_failed) {
                (Server::Failed(_), false) if held => format!(
                    "machines are on the server's {}; the server needs the fix above to go further",
                    st.running
                ),
                (_, _) if failed => "done, with failures above".to_owned(),
                _ => "the fleet is up to date".to_owned(),
            };
            println!("{end}");
            let next = st
                .rollout
                .as_ref()
                .and_then(crate::cli::fleet_update::what_next);
            if let Some(next) = next.filter(|_| machine_failed) {
                println!("{next}");
            }
            return Ok(i32::from(failed));
        }
        if moved.elapsed() >= GIVE_UP {
            println!(
                "\nno machine has got further for {} minutes:",
                GIVE_UP.as_secs() / 60
            );
            for (_, m) in machines.iter().filter(|(_, m)| !m.finished()) {
                println!("  {}", m.line());
            }
            if let Server::Waiting(l) = &server {
                println!("  {l}");
            }
            if st.rollout.as_ref().is_some_and(|r| r.stopped.is_none()) {
                println!("the server goes on with them by itself");
            }
            return Ok(1);
        }
    }
}

/// How often `pooltime fleet move` asks where the move is.
const MOVE_POLL: Duration = Duration::from_secs(2);
/// How long it keeps asking while the server can't be reached.
const MOVE_UNREACHABLE_FOR: Duration = Duration::from_secs(120);

/// The session `arg` names: its id, else the one session so named or whose id starts with it
/// (a name and a prefix naming different sessions is ambiguous).
fn pick_session<'a>(snap: &'a Snapshot, arg: &str) -> anyhow::Result<&'a FleetSession> {
    let arg = arg.trim();
    anyhow::ensure!(!arg.is_empty(), "give a session id or name");
    if let Some(s) =
        crate::fleet::server::registry::named(&snap.sessions, &snap.offline_sessions, arg)
    {
        return Ok(s);
    }
    // Sessions so named, then those whose id starts with it: one of either, or the choice.
    let mut found: Vec<&FleetSession> = snap
        .sessions
        .iter()
        .filter(|s| s.info.name == arg)
        .collect();
    for s in snap
        .sessions
        .iter()
        .filter(|s| s.info.session_id.starts_with(arg))
    {
        if !found.iter().any(|f| f.info.session_id == s.info.session_id) {
            found.push(s);
        }
    }
    match found.as_slice() {
        [one] => Ok(one),
        [] => anyhow::bail!("no session in the fleet has the id or name {arg}"),
        many => {
            let list: Vec<String> = many
                .iter()
                .map(|s| format!("  {}  {} on {}", s.info.session_id, s.info.name, s.machine))
                .collect();
            anyhow::bail!(
                "{arg} matches {} sessions; give its id:\n{}",
                many.len(),
                list.join("\n")
            )
        }
    }
}

/// The sessions `--all` respawns: those that run an older Claude Code than their machine has.
fn outdated(snap: &Snapshot) -> Vec<&FleetSession> {
    let old = |s: &&FleetSession| {
        s.offline_since.is_none() && s.info.claude.as_ref().is_some_and(|c| c.update.is_some())
    };
    snap.sessions.iter().filter(old).collect()
}

/// The machines whose sessions' versions `--all` can't tell: offline, on a pooltime that doesn't
/// report them, or with a Claude Code whose version isn't known now.
fn unchecked(snap: &Snapshot) -> Vec<&str> {
    let known = |m: &&MachineInfo| {
        let reports = |c: &String| c == crate::fleet::proto::capability::RESPAWN;
        m.online && m.cc_version.is_some() && m.capabilities.iter().any(reports)
    };
    let unknown = snap.machines.iter().filter(|m| !known(m));
    unknown.map(|m| m.name.as_str()).collect()
}

async fn rename_machine(paths: &Paths, machine: &str, name: &str) -> anyhow::Result<i32> {
    let cfg = ViewConfig::load(&paths.fleet_dir())?;
    let client = Client::new(&cfg)?;
    let left = match client.rename_machine(machine, name).await {
        Ok(left) => left,
        Err(e) => {
            let why = refusal(&e);
            match refused(&e).map(|r| r.status.as_u16()) {
                // A server that knows the route names the machine it doesn't know.
                Some(404) if !why.contains(machine) => println!(
                    "the fleet server can't rename a machine yet: update it first (`pooltime fleet update`)"
                ),
                Some(403) => println!(
                    "this view ({}) isn't an admin of the fleet server: there, `pooltime server promote {}`",
                    cfg.name, cfg.name
                ),
                _ => println!("not renamed: {why}"),
            }
            return Ok(1);
        }
    };
    println!(
        "{machine} is {name} now, for the whole fleet. Its agent takes the name over by itself and \
         restarts at a quiet moment; sessions keep running."
    );
    for l in left {
        println!("- {l}");
    }
    Ok(0)
}

async fn respawn(paths: &Paths, args: RespawnArgs) -> anyhow::Result<i32> {
    use crate::fleet::proto::server_capability;
    let client = Client::new(&ViewConfig::load(&paths.fleet_dir())?)?;
    let snap = client.snapshot().await?;
    anyhow::ensure!(
        snap.server_capabilities
            .iter()
            .any(|c| c == server_capability::RESPAWN),
        "the fleet server can't respawn sessions: update pooltime there"
    );
    let targets = match &args.session {
        Some(s) => vec![pick_session(&snap, s)?],
        None => outdated(&snap),
    };
    let unknown = unchecked(&snap);
    if args.all && !unknown.is_empty() {
        println!(
            "not checked (offline, an older pooltime, or its Claude Code version is unknown): {}",
            unknown.join(", ")
        );
    }
    if targets.is_empty() {
        println!("no session is known to run an older Claude Code than its machine has");
        return Ok(0);
    }
    let mut code = 0;
    for s in targets {
        let (name, on) = (&s.info.name, &s.machine);
        match client.session_action(&s.info.session_id, "respawn").await {
            Ok((_, r)) => println!("{name} on {on}: {}", respawn_words(&r)),
            Err(e) => {
                println!("{name} on {on}: can't respawn: {}", refusal(&e));
                code = 1;
            }
        }
    }
    Ok(code)
}

/// A move's progress line: its step, then its detail and error when it has them.
fn move_line(rec: &MoveRecord) -> String {
    let mut line = step_words(rec.state);
    for part in [&rec.detail, &rec.error].into_iter().flatten() {
        line.push_str(" · ");
        line.push_str(part);
    }
    line
}

/// What the server said when it refused, else the error.
fn refusal(e: &anyhow::Error) -> String {
    refused(e).map_or_else(|| format!("{e:#}"), |r| r.message.clone())
}

/// What `pooltime fleet move` says when it gave up on a move's check and could not cancel it
/// (`e`): an older fleet server has no `cancel-check` (`404`), so the move was not cancelled and
/// may still start.
fn give_up_failed(name: &str, waited: u64, move_id: &str, e: &anyhow::Error) -> String {
    if refused(e).is_some_and(|r| r.status == reqwest::StatusCode::NOT_FOUND) {
        format!(
            "the move of {name} is still checking after {waited} s, and the fleet server is too \
             old to cancel only a check: the move was not cancelled and may still start; abort \
             it with pooltime fleet move --abort {move_id}"
        )
    } else {
        format!(
            "the move of {name} is still checking after {waited} s and could not be aborted \
             ({}); it may still start; abort it with pooltime fleet move --abort {move_id}",
            refusal(e)
        )
    }
}

/// `pooltime fleet move`.
async fn move_session(paths: &Paths, args: MoveArgs) -> anyhow::Result<i32> {
    use crate::fleet::proto::{server_capability, MoveStep};
    use std::time::Instant;
    let cfg = ViewConfig::load(&paths.fleet_dir())?;
    let client = Client::new(&cfg)?;
    let snap = client.snapshot().await?;
    anyhow::ensure!(
        snap.server_capabilities
            .iter()
            .any(|c| c == server_capability::MOVE),
        "the fleet server can't move sessions: update pooltime there"
    );
    if args.abort && crate::fleet::proto::valid_move_id(&args.session) {
        let id = &args.session;
        return Ok(match client.abort_move(id).await {
            Ok(rec) => {
                println!("aborting move {id} to {}: {}", rec.to, move_line(&rec));
                0
            }
            Err(e) => {
                println!("can't abort move {id}: {}", refusal(&e));
                1
            }
        });
    }
    let s = pick_session(&snap, &args.session)?;
    let (sid, name) = (s.info.session_id.clone(), s.info.name.clone());
    if args.abort {
        let Some(m) = s.info.moving.as_ref().filter(|m| {
            !matches!(
                m.step,
                MoveStep::Done | MoveStep::Aborted | MoveStep::Failed
            )
        }) else {
            println!("{name} is not moving");
            return Ok(1);
        };
        return Ok(match client.abort_move(&m.move_id).await {
            Ok(rec) => {
                println!(
                    "aborting the move of {name} to {}: {}",
                    rec.to,
                    move_line(&rec)
                );
                0
            }
            Err(e) => {
                println!("can't abort the move of {name}: {}", refusal(&e));
                1
            }
        });
    }
    let to = args.to.unwrap_or_default();
    if args.check {
        if !snap
            .server_capabilities
            .iter()
            .any(|c| c == server_capability::MOVE_CHECK)
        {
            println!(
                "can't check moving {name}: the fleet server needs a newer pooltime (update the \
                 fleet)"
            );
            return Ok(1);
        }
        return Ok(match client.check_move(&sid, &to, args.force).await {
            Ok(rec) => {
                let (text, code) = check_report(&name, &rec);
                println!("{text}");
                code
            }
            Err(e) => {
                println!("can't check moving {name}: {}", refusal(&e));
                1
            }
        });
    }
    let accepted = match client.move_session(&sid, &to, args.force).await {
        Ok(a) => a,
        Err(e) => {
            println!("can't move {name}: {}", refusal(&e));
            return Ok(1);
        }
    };
    // The check first (when the target can): the move has started only once it passed.
    let check_until = Instant::now() + crate::fleet::server::moves::CHECK_WAIT;
    let checked = loop {
        match client.get_move(&accepted.move_id).await {
            Ok(r) if r.state == MoveStep::Checking => {
                if Instant::now() >= check_until {
                    // Given up: it must not go on unchecked behind our back. Only a move still
                    // checking is aborted; a check that ended meanwhile is followed as it went.
                    let waited = crate::fleet::server::moves::CHECK_WAIT.as_secs();
                    match client.cancel_check(&accepted.move_id).await {
                        Ok(r) if r.state == MoveStep::Aborted => {
                            println!(
                                "the move of {name} was still checking after {waited} s; \
                                 aborted it while checking (nothing was moved)"
                            );
                            return Ok(1);
                        }
                        Ok(r) => {
                            if !r.ended() {
                                println!(
                                    "the check of {name}'s move ended as it was given up: the \
                                     move is going"
                                );
                            }
                            break Some(r);
                        }
                        Err(e) => {
                            println!("{}", give_up_failed(&name, waited, &accepted.move_id, &e));
                            return Ok(1);
                        }
                    }
                }
            }
            Ok(r) => break Some(r),
            Err(e) if refused(&e).is_some_and(|r| definite(r.status)) => {
                println!("can't follow the move of {name}: {}", refusal(&e));
                return Ok(1);
            }
            // Not reachable now: the loop below keeps asking.
            Err(_) => break None,
        }
        tokio::time::sleep(Duration::from_millis(500)).await;
    };
    if let Some(rec) = checked.as_ref().filter(|r| r.check) {
        let (text, _) = check_report(name.as_str(), rec);
        // The report's last line is the dry run's verdict: a real move says its own.
        let lines: Vec<&str> = text.lines().collect();
        println!("{}", lines[..lines.len() - 1].join("\n"));
        if rec.ended() {
            println!("the move of {name} {}", step_words(rec.state));
            return Ok(1);
        }
    }
    println!(
        "moving {name} from {} to {} (move {}); ctrl+c stops following, not the move",
        s.machine, accepted.to, accepted.move_id
    );
    let mut last = String::new();
    let mut last_ok = Instant::now();
    let mut took_over_at: Option<Instant> = None;
    loop {
        tokio::time::sleep(MOVE_POLL).await;
        let rec = match client.get_move(&accepted.move_id).await {
            Ok(r) => {
                last_ok = Instant::now();
                r
            }
            // The server answered no (the move is gone, this view may not): no use asking again.
            Err(e) if refused(&e).is_some_and(|r| definite(r.status)) => {
                println!("can't follow the move of {name}: {}", refusal(&e));
                return Ok(1);
            }
            Err(e) if last_ok.elapsed() < MOVE_UNREACHABLE_FOR => {
                tracing::debug!(error = %format!("{e:#}"), "fleet move: no answer yet");
                continue;
            }
            Err(e) => {
                println!(
                    "the fleet server has been unreachable for {MOVE_UNREACHABLE_FOR:?}: {e:#}"
                );
                return Ok(1);
            }
        };
        let line = move_line(&rec);
        if line != last {
            println!("{line}");
            last = line;
        }
        let took_over = if rec.committed() && rec.target_done {
            took_over_at.get_or_insert_with(Instant::now).elapsed()
        } else {
            took_over_at = None;
            Duration::ZERO
        };
        if let Some((text, code)) = follow_end(&name, &rec, took_over) {
            println!("{text}");
            if code == 0 {
                left_behind(&rec).iter().for_each(|l| println!("{l}"));
            }
            return Ok(code);
        }
    }
}

/// What a finished move left on its source, a line each: names and why, never content.
fn left_behind(rec: &MoveRecord) -> Vec<String> {
    if rec.skipped.is_empty() {
        return Vec::new();
    }
    let mut lines = vec![format!("left on {}, not moved:", rec.from)];
    lines.extend(
        rec.skipped
            .iter()
            .map(|s| format!("  {}  ({})", s.path, s.why)),
    );
    lines
}

/// What `pooltime fleet move --check` prints of a check's record `rec`, and its exit code: 0 when
/// the move could go ahead.
fn check_report(name: &str, rec: &MoveRecord) -> (String, i32) {
    use crate::fleet::proto::MoveStep;
    let done = rec.state == MoveStep::Done;
    let ok = done && rec.not_checked.is_empty();
    let mut lines = vec![format!(
        "checked moving {name} from {} to {}:",
        rec.from, rec.to
    )];
    for f in &rec.findings {
        let mark = if f.blocking { "blocks" } else { "ok    " };
        lines.push(format!("  {mark}  {}", f.text));
    }
    // An error the findings don't say (a machine that didn't answer).
    if !done && rec.findings.iter().all(|f| !f.blocking) {
        let why = rec.error.as_deref().unwrap_or("the check did not finish");
        lines.push(format!("  blocks  {why}"));
    }
    lines.push(if ok {
        format!("{name} can move to {}; nothing was moved", rec.to)
    } else if done {
        format!(
            "{name} was not fully checked ({} did not answer); nothing was moved",
            rec.not_checked.join(" and ")
        )
    } else {
        format!("{name} can't move to {} now; nothing was moved", rec.to)
    });
    (lines.join("\n"), if ok { 0 } else { 1 })
}

/// How long `pooltime fleet move` waits for the source's cleanup once the target runs the
/// session (a source that is away or keeps the session's folder could take hours).
const CLEANUP_WAIT: Duration = Duration::from_secs(30);

/// A refusal that asking again won't change: any 4xx but a rate limit.
fn definite(status: reqwest::StatusCode) -> bool {
    status.is_client_error() && status != reqwest::StatusCode::TOO_MANY_REQUESTS
}

/// Whether following the move ends at `rec`, with what to say and the exit code; `took_over` is
/// how long the target has been running the session (zero before).
fn follow_end(name: &str, rec: &MoveRecord, took_over: Duration) -> Option<(String, i32)> {
    use crate::fleet::proto::MoveStep;
    match rec.state {
        MoveStep::Done => Some((format!("{name} moved to {}", rec.to), 0)),
        MoveStep::Aborted | MoveStep::Failed => {
            Some((format!("the move of {name} {}", step_words(rec.state)), 1))
        }
        _ if rec.committed() && rec.target_done && took_over >= CLEANUP_WAIT => {
            let cleanup = rec
                .error
                .as_deref()
                .or(rec.detail.as_deref())
                .unwrap_or("pending");
            Some((
                format!(
                    "{name} moved to {}; the source's cleanup: {cleanup}",
                    rec.to
                ),
                0,
            ))
        }
        _ => None,
    }
}

#[cfg(test)]
mod tests {
    use super::*;

    #[test]
    fn giving_up_on_an_older_server_says_the_move_was_not_cancelled() {
        let refusal = |status: u16| -> anyhow::Error {
            crate::fleet::retry::Refused {
                status: reqwest::StatusCode::from_u16(status).unwrap(),
                retry_after: None,
                message: "no".into(),
                code: None,
            }
            .into()
        };
        let old = give_up_failed("fix-login", 95, "m0123456789abcdef", &refusal(404));
        assert!(
            old.contains(
                "too old to cancel only a check: the move was not cancelled and may \
                          still start"
            ) && old.ends_with("pooltime fleet move --abort m0123456789abcdef"),
            "{old}"
        );
        let other = give_up_failed("fix-login", 95, "m0123456789abcdef", &refusal(500));
        assert!(
            other.contains("could not be aborted (no); it may still start"),
            "{other}"
        );
    }

    #[test]
    fn the_profile_defaults_to_this_shells_at_the_same_place_in_the_machines_home() {
        let home = std::path::Path::new("/Users/laptop-user");
        // Unset (or empty): none, so the machine's `~/.claude`, like here.
        assert_eq!(profile_for(None, None, home), None);
        assert_eq!(profile_for(None, Some(""), home), None);
        // This shell's profile, moved into the machine's home.
        assert_eq!(
            profile_for(None, Some("/Users/laptop-user/.claude-personal"), home).as_deref(),
            Some("~/.claude-personal")
        );
        // `--profile ~/.claude-personal`, which the shell expanded here, wins.
        assert_eq!(
            profile_for(
                Some("/Users/laptop-user/.claude-personal/"),
                Some("/Users/laptop-user/.claude-work"),
                home
            )
            .as_deref(),
            Some("~/.claude-personal")
        );
        // Already in `~` form, or outside this home: as given.
        assert_eq!(
            profile_for(Some("~/.claude-personal"), None, home).as_deref(),
            Some("~/.claude-personal")
        );
        assert_eq!(
            profile_for(Some("/opt/claude-fleet"), None, home).as_deref(),
            Some("/opt/claude-fleet")
        );
        // A folder merely starting with the home's name is not in it.
        assert_eq!(
            profile_for(Some("/Users/laptop-user2/.claude-x"), None, home).as_deref(),
            Some("/Users/laptop-user2/.claude-x")
        );
        // Its id is what groups sessions across machines.
        assert_eq!(onboard::profile_id("~/.claude-personal"), "claude-personal");
        assert_eq!(onboard::profile_id("~/.claude"), "default");
    }

    #[test]
    fn a_session_is_named_by_id_prefix_or_name() {
        use crate::fleet::proto::SessionInfo;
        let s = |machine: &str, id: &str, name: &str| FleetSession {
            machine: machine.into(),
            info: SessionInfo {
                session_id: id.into(),
                name: name.into(),
                ..Default::default()
            },
            offline_since: None,
            placement: None,
        };
        let snap = Snapshot {
            sessions: vec![
                s("laptop", "abc123", "fix the bug"),
                s("mini-1", "abd456", "docs"),
                s("mini-1", "ffe789", "docs"),
            ],
            ..Default::default()
        };
        let id = |arg| pick_session(&snap, arg).map(|s| s.info.session_id.clone());
        assert_eq!(id("abc123").unwrap(), "abc123");
        assert_eq!(id("abd").unwrap(), "abd456");
        assert_eq!(id("fix the bug").unwrap(), "abc123");
        let many = id("ab").unwrap_err().to_string();
        assert!(many.contains("matches 2 sessions"), "{many}");
        assert!(many.contains("abc123  fix the bug on laptop"), "{many}");
        assert!(id("docs").unwrap_err().to_string().contains("ffe789"));
        assert!(id("nope").is_err());
        // A name that is also the start of another session's id: both are listed.
        let mut snap2 = snap.clone();
        snap2.sessions[1].info.name = "ffe".into();
        let both = pick_session(&snap2, "ffe").unwrap_err().to_string();
        assert!(both.contains("abd456") && both.contains("ffe789"), "{both}");
        // The name and the prefix name the same session: no doubt.
        snap2.sessions[0].info.name = "abc".into();
        assert_eq!(
            pick_session(&snap2, "abc").unwrap().info.session_id,
            "abc123"
        );
        assert!(id(" ").is_err());
        // Another id it goes by (`$CLAUDE_CODE_SESSION_ID` after a `/clear`) names it, but never
        // before the session whose own id it is.
        snap2.sessions[0].info.other_ids = vec!["fff000".into(), "abd456".into()];
        let id = |arg| pick_session(&snap2, arg).map(|s| s.info.session_id.clone());
        assert_eq!(id("fff000").unwrap(), "abc123");
        assert_eq!(id("abd456").unwrap(), "abd456");
        // Nor when that one is offline: another session is not taken for it.
        let mut snap3 = snap2.clone();
        snap3.offline_sessions = vec![snap3.sessions.remove(1)];
        assert!(pick_session(&snap3, "abd456").is_err());
    }

    #[test]
    fn a_move_line_has_its_step_detail_and_error() {
        use crate::fleet::proto::MoveStep;
        let mut rec = MoveRecord::new(
            "m0123456789abcdef".into(),
            "s1".into(),
            "laptop".into(),
            "mini-1".into(),
            false,
            "fix the bug".into(),
            None,
            None,
            None,
            std::time::SystemTime::UNIX_EPOCH,
        );
        rec.state = MoveStep::WindingDown;
        assert_eq!(move_line(&rec), "winding down");
        rec.state = MoveStep::Cloning;
        rec.detail = Some("fetching 40%".into());
        assert_eq!(move_line(&rec), "cloning · fetching 40%");
        rec.state = MoveStep::Aborted;
        rec.detail = None;
        rec.error = Some("the pack is too big".into());
        assert_eq!(move_line(&rec), "aborted · the pack is too big");
        assert!(left_behind(&rec).is_empty());
        rec.skipped = vec![crate::fleet::proto::Skipped {
            path: "server.pem".into(),
            bytes: 3,
            why: "a secret: never copied".into(),
        }];
        assert_eq!(
            left_behind(&rec),
            [
                "left on laptop, not moved:",
                "  server.pem  (a secret: never copied)"
            ]
        );
    }

    #[test]
    fn a_check_prints_its_findings_and_exits_non_zero_when_blocked() {
        use crate::fleet::proto::{CheckFinding, CheckKind, MoveStep};
        let mut rec = MoveRecord::new(
            "m0123456789abcdef".into(),
            "s1".into(),
            "laptop".into(),
            "mini-1".into(),
            false,
            "fix".into(),
            None,
            None,
            None,
            std::time::SystemTime::now(),
        );
        rec.state = MoveStep::Done;
        rec.findings = vec![CheckFinding::note(
            CheckKind::Destination,
            "a new worktree .claude/worktrees/fix",
        )];
        let (text, code) = check_report("fix", &rec);
        assert_eq!(code, 0);
        // A machine that didn't answer: done, but never a pass.
        let mut unchecked = rec.clone();
        unchecked.not_checked = vec!["mini-1".into()];
        let (t, c) = check_report("fix", &unchecked);
        assert_eq!(c, 1);
        assert!(
            t.ends_with("fix was not fully checked (mini-1 did not answer); nothing was moved"),
            "{t}"
        );
        assert_eq!(
            text,
            "checked moving fix from laptop to mini-1:\n  ok      a new worktree \
             .claude/worktrees/fix\nfix can move to mini-1; nothing was moved"
        );
        rec.state = MoveStep::Failed;
        rec.findings
            .push(CheckFinding::block(CheckKind::Git, "mini-1 has git 2.25.1"));
        let (text, code) = check_report("fix", &rec);
        assert_eq!(code, 1);
        assert!(
            text.contains("\n  blocks  mini-1 has git 2.25.1\n"),
            "{text}"
        );
        assert!(text.ends_with("fix can't move to mini-1 now; nothing was moved"));
        // Failed without a blocking finding (a machine that didn't answer): the error.
        rec.findings.clear();
        rec.error = Some("machine mini-1 did not answer the move's check within 60 s".into());
        let (text, code) = check_report("fix", &rec);
        assert_eq!(code, 1);
        assert!(
            text.contains("  blocks  machine mini-1 did not answer"),
            "{text}"
        );
    }

    #[test]
    fn following_a_move_ends_once_the_target_runs_it_a_while() {
        use crate::fleet::proto::MoveStep;
        let mut rec = MoveRecord::new(
            "m0123456789abcdef".into(),
            "s1".into(),
            "laptop".into(),
            "mini-1".into(),
            false,
            "fix the bug".into(),
            None,
            None,
            None,
            std::time::SystemTime::UNIX_EPOCH,
        );
        let end = |rec: &MoveRecord, secs| follow_end("fix", rec, Duration::from_secs(secs));
        rec.state = MoveStep::Packing;
        assert_eq!(end(&rec, 600), None);
        // Committed, the target still starting it: keep following.
        rec.committed_at = Some(std::time::SystemTime::UNIX_EPOCH);
        rec.state = MoveStep::Resuming;
        assert_eq!(end(&rec, 600), None);
        // The target runs it; the source cleans up (or is away): a while, then done.
        rec.target_done = true;
        rec.state = MoveStep::Running;
        assert_eq!(end(&rec, 5), None);
        assert_eq!(
            end(&rec, 30),
            Some((
                "fix moved to mini-1; the source's cleanup: pending".into(),
                0
            ))
        );
        rec.state = MoveStep::CleaningUp;
        rec.error = Some("the session's worktree changed after the move; remove it by hand".into());
        let (text, code) = end(&rec, 31).unwrap();
        assert_eq!(code, 0);
        assert!(
            text.ends_with(
                "cleanup: the session's worktree changed after the move; remove it by hand"
            ),
            "{text}"
        );
        rec.state = MoveStep::Done;
        rec.error = None;
        assert_eq!(end(&rec, 0), Some(("fix moved to mini-1".into(), 0)));
        rec.state = MoveStep::Aborted;
        assert_eq!(end(&rec, 0).unwrap().1, 1);
        assert!(definite(reqwest::StatusCode::NOT_FOUND));
        assert!(definite(reqwest::StatusCode::FORBIDDEN));
        assert!(!definite(reqwest::StatusCode::TOO_MANY_REQUESTS));
        assert!(!definite(reqwest::StatusCode::BAD_GATEWAY));
    }

    #[test]
    fn a_reason_reads_one_sentence_per_line() {
        assert_eq!(
            indented("needs root: x is not writable. To update it: do y."),
            "  needs root: x is not writable\n  To update it: do y"
        );
    }

    #[test]
    fn the_default_name_is_the_short_host() {
        assert_eq!(default_name("me@mini-1.example.lan"), "mini-1");
        assert_eq!(default_name("mini-2"), "mini-2");
        assert_eq!(default_name("me@10.0.0.5"), "10.0.0.5");
    }

    #[test]
    fn respawn_all_takes_outdated_sessions_and_names_the_machines_it_cannot_check() {
        use crate::fleet::proto::{capability, ClaudeInfo, SessionInfo};
        let machine = |name: &str, online, caps: &[&str]| MachineInfo {
            name: name.into(),
            online,
            cc_version: Some("2.1.400".into()),
            capabilities: caps.iter().map(|c| (*c).to_owned()).collect(),
            ..Default::default()
        };
        let session = |id: &str, update: Option<&str>| FleetSession {
            machine: "a".into(),
            info: SessionInfo {
                session_id: id.into(),
                claude: Some(ClaudeInfo {
                    version: "2.1.399".into(),
                    update: update.map(str::to_owned),
                    ..Default::default()
                }),
                ..Default::default()
            },
            placement: Default::default(),
            offline_since: Default::default(),
        };
        let snap = Snapshot {
            machines: vec![
                machine("a", true, &[capability::RESPAWN]),
                machine("old", true, &[capability::STOP]),
                machine("off", false, &[capability::RESPAWN]),
            ],
            sessions: vec![session("s1", Some("2.1.400")), session("s2", None)],
            ..Default::default()
        };
        let ids: Vec<&str> = outdated(&snap)
            .iter()
            .map(|s| s.info.session_id.as_str())
            .collect();
        assert_eq!(ids, ["s1"]);
        assert_eq!(unchecked(&snap), ["old", "off"]);
    }

    #[test]
    fn counts_of_prompts_are_listed_by_project_with_why_one_is_no_kind() {
        use crate::fleet::prompt_kind::{Kind, Why};
        let count = |project: &str, words: &[&str], why: &[Why], asked| PromptCount {
            project: project.into(),
            kind: Kind {
                tool: "Bash".into(),
                words: words.iter().map(|w| (*w).to_owned()).collect(),
                why: why.iter().copied().collect(),
            },
            asked,
            allowed: 2,
            ..Default::default()
        };
        let several = [Why::SeveralCommands, Why::ShellExpansion];
        let text = prompts_text(&[
            count("acme/books", &["make", "check"], &[], 3),
            count("acme/shop", &["cd", "git status", "for"], &several, 12),
        ]);
        let want = "acme/books
  asked  allowed  denied
      3        2       0  Bash make check

acme/shop
  asked  allowed  denied
     12        2       0  Bash cd; git status; for
                          no kind: more than one command, the shell fills something in ($ or `)

Allowed and denied are answers from a view. The rest was answered in the session, or not at all.
";
        assert_eq!(text, want);
        assert_eq!(prompts_text(&[]), "No permission prompt was counted yet.\n");
    }
}
